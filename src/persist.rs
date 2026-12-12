use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::app::{
    AutoUpdate, Background, BranchCheck, ButtonHoverStyle, ChangedRowEffect, ClaudeAgent,
    CliHelpMode, ColumnFlags, Contrast, DesignLayout, DiffView, HelpTab, IconStyle, InfoLayout,
    RepoPageColumns, RepoPageStashColumns, RepoTabsMode, ResultDiffView, RightView, SelectionStyle,
    SettingsLayout, SortColumn, SortDir, SplitterMode, Theme, TooltipPrefs, UpdateInterval,
};

/// `state.json` schema version. Files carrying this key load via the nested path; files without it
/// (or `0`) are the legacy FLAT schema and migrate through `LegacyFlatState` → `From`. Bump only
/// when the nested *shape* changes again.
pub const SCHEMA_VERSION: u32 = 1;

/// UI preferences persisted between runs at `~/.config/polygit/state.json`, grouped into logical
/// sections (mirroring the Settings UI plus a few non-settings groups). `#[serde(default)]` on every
/// section + sub-struct keeps partial / future files loadable; a whole missing section defaults from
/// the sub-struct's `Default`. Old FLAT files (no `version`) migrate once via `LegacyFlatState`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedState {
    /// Schema version (see `SCHEMA_VERSION`). Present ⇒ nested; absent/0 ⇒ legacy flat.
    pub version: u32,
    pub agent: AgentPrefs,
    /// Org-coverage panel preferences (where forks are cloned).
    pub coverage: CoveragePrefs,
    /// File-explorer preferences (columns, sort, date format).
    pub explorer: crate::explorer::ExplorerPrefs,
    pub interaction: InteractionPrefs,
    /// Perf-panel placement and graph settings.
    pub perf: PerfPrefs,
    pub layout: LayoutPrefs,
    pub lists: ListPrefs,
    pub pull_requests: PullRequestPrefs,
    pub repo_page: RepoPagePrefs,
    pub session: SessionState,
    pub sync: SyncPrefs,
    pub theming: ThemingPrefs,
    pub tooltips: TooltipPrefs,
    pub updates: UpdatePrefs,
    pub view: ViewPrefs,
    pub workspaces: WorkspacePrefs,
}

/// AI coding-agent launch (the `c` hotkey).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentPrefs {
    /// Which agent CLI `c` launches (claude / codex / gemini).
    pub claude_agent: ClaudeAgent,
    /// Append the agent's "bypass all approval prompts" flag when launching.
    pub claude_skip_permissions: bool,
}

/// Org-coverage panel (the `C` hotkey): what the clone and layout actions do.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CoveragePrefs {
    /// Subdirectory (under the scan root) that forked repos are cloned into. Empty puts them
    /// alongside everything else. Default `forks`.
    pub forks_subdir: String,
    /// Destination path template — see `layout::LayoutTemplate`. Default `{repo}` (flat), because
    /// most repos in a real org cluster with nothing and an eager default scatters them.
    pub layout: String,
    /// How many name tokens form a prefix-family key.
    pub prefix_depth: usize,
    /// Clone with `--filter=blob:none`: full history, file contents on demand.
    pub blobless: bool,
    /// Skip repos larger than this many kilobytes. `0` = no limit.
    pub max_size_kb: u64,
    /// Where clones land, when it should not follow the scan root.
    pub clone_root: Option<PathBuf>,
}

impl Default for CoveragePrefs {
    fn default() -> Self {
        Self {
            forks_subdir: "forks".to_string(),
            layout: "{repo}".to_string(),
            prefix_depth: 1,
            blobless: false,
            max_size_kb: 0,
            clone_root: None,
        }
    }
}

/// The perf panel: where it sits and what its graph shows.
///
/// Placement is a corner plus an inset, never a rect — see `crate::perf::PlacementPrefs`. Nothing
/// here is clamped on load: an absurd offset from a hand-edited file or a future build loads as
/// written and is clamped only when it is resolved against the terminal actually in front of the
/// user. Clamping at load would do it against whatever size that session happens to start at, and
/// write the wrong answer back permanently.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PerfPrefs {
    pub placement: crate::perf::PlacementPrefs,
    pub graph: crate::perf::GraphPrefs,
}

/// Mouse / attention interaction.
#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct InteractionPrefs {
    /// Highlight actionable elements under the mouse (enables all-motion tracking). Default on.
    pub hover_effects: bool,
    /// Post-change attention indicator on changed cells: off / flash / highlight.
    pub changed_row_effect: ChangedRowEffect,
}

impl Default for InteractionPrefs {
    fn default() -> Self {
        InteractionPrefs { hover_effects: true, changed_row_effect: ChangedRowEffect::default() }
    }
}

/// Pane geometry + layout chrome (split ratios, borders, padding, splitter, info/result panels).
#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutPrefs {
    /// 1-cell padding inside every bordered panel/modal. Default on.
    pub panel_padding: bool,
    /// Draw borders around the two main panes. Default on.
    pub show_borders: bool,
    /// How the pane splitters are presented (dedicated lane vs hover grip). Default hover.
    pub splitter_mode: SplitterMode,
    /// Periodic local branch/status refresh (off / auto). Default off.
    pub branch_check: BranchCheck,
    /// Info panel grouping layout (titled / spaced / flat). Default titled.
    pub info_layout: InfoLayout,
    /// Left/right splitter position (0 ⇒ use the default; clamped on load).
    pub split_ratio: f64,
    /// Info/result split ratio inside the preview (info-panel fraction).
    pub preview_split_ratio: f64,
    /// Restored repo-panel height as a fraction of the main area (0 ⇒ default).
    pub dock_ratio: f64,
    /// The result/log panel (bottom of the preview) was shown on last exit. Default on.
    pub show_result_panel: bool,
    /// The info block (`i`) was shown on last exit.
    pub info_pinned: bool,
}

impl Default for LayoutPrefs {
    fn default() -> Self {
        LayoutPrefs {
            panel_padding: true,
            show_borders: true,
            splitter_mode: SplitterMode::Hover,
            branch_check: BranchCheck::default(),
            info_layout: InfoLayout::default(),
            split_ratio: 0.0,
            preview_split_ratio: 0.0,
            dock_ratio: 0.0,
            show_result_panel: true,
            info_pinned: false,
        }
    }
}

/// Repo-list display: grouping/tree, columns, sort, favorites.
#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ListPrefs {
    /// Grouped list view was on at last exit. Default on.
    pub grouping_enabled: bool,
    /// Directory-tree view was on at last exit.
    pub tree_enabled: bool,
    /// Hide the dash-fill leader lines in group / folder headers.
    pub hide_folder_lines: bool,
    /// Repo-list sort column. Tolerant: removed `"discovery"` (and unknown) → `Name`.
    #[serde(deserialize_with = "sort_column_tolerant")]
    pub sort_column: SortColumn,
    /// Repo-list sort direction.
    pub sort_dir: SortDir,
    /// Favorited repos, keyed by ABSOLUTE path (`favorite_key` in `app/types.rs`).
    pub favorites: Vec<String>,
    /// Pin a "★ Favorites" section to the top of the list.
    pub favorites_first: bool,
    /// Which list columns are shown.
    pub columns: ColumnFlags,
    /// Hide zero-count cells in the list columns (emoji mode always hides them).
    pub hide_zero_counts: bool,
}

impl Default for ListPrefs {
    fn default() -> Self {
        ListPrefs {
            grouping_enabled: true,
            tree_enabled: false,
            hide_folder_lines: false,
            sort_column: SortColumn::default(),
            sort_dir: SortDir::default(),
            favorites: Vec::new(),
            favorites_first: false,
            columns: ColumnFlags::default(),
            hide_zero_counts: false,
        }
    }
}

/// Pull-request display.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PullRequestPrefs {
    /// Surface merged & closed PRs (not just open) in the PR column + info panel.
    pub show_merged_prs: bool,
}

/// Auto-pull-on-launch policy.
#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPrefs {
    /// Pull every repo automatically on launch. Default on.
    pub auto_pull_on_launch: bool,
    /// Skip the launch auto-pull above this many repos (`0` = no limit). Default 100.
    pub auto_pull_max_repos: u32,
    /// Allow the launch auto-pull while the directory-tree view is active.
    pub auto_pull_in_tree: bool,
    /// Max parallel pulls: whether the cap is an exact count or a percentage of CPU cores.
    pub max_pull_mode: crate::app::MaxPullMode,
    /// The exact worker count (Exact mode). `0` ⇒ all cores.
    pub max_pull_exact: u32,
    /// The percentage of cores (Percent mode). `0` ⇒ 100%.
    pub max_pull_percent: u32,
}

impl Default for SyncPrefs {
    fn default() -> Self {
        SyncPrefs {
            auto_pull_on_launch: true,
            auto_pull_max_repos: 100,
            auto_pull_in_tree: false,
            max_pull_mode: crate::app::MaxPullMode::Percent,
            max_pull_exact: 0,
            max_pull_percent: 100,
        }
    }
}

/// Colors + glyphs.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemingPrefs {
    /// Glyph set (Unicode vs emoji).
    pub icon_style: IconStyle,
    /// Color theme (auto / dark / light).
    pub theme: Theme,
    /// Background tone (normal / soft). `None` in pre-split files; `resolve_background` derives it.
    pub background: Option<Background>,
    /// Contrast level (normal / soft).
    pub contrast: Contrast,
    /// Selected-row highlight style (blue bar vs subtle tint).
    pub selection_style: SelectionStyle,
    /// Button hover style (reverse-video vs soft tint).
    pub button_hover_style: ButtonHoverStyle,
}

/// Self-update from published GitHub releases (distinct from the local new-build watcher).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatePrefs {
    /// Update policy for published releases (off / notify / install).
    pub auto_update: AutoUpdate,
    /// How often the self-update check polls GitHub (daily / weekly).
    pub update_interval: UpdateInterval,
    /// Unix seconds of the last release check (cadence spans launches).
    pub last_update_check: i64,
}

/// Saved workspaces + folder bookmarks.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspacePrefs {
    /// Named workspaces: name → folders/roots (absolute paths).
    pub workspaces: HashMap<String, Vec<String>>,
    /// Legacy single workspace — folded into `workspaces["default"]` by `migrated()` when
    /// `workspaces` is empty. No longer written.
    pub roots: Vec<String>,
    /// Bookmarked folders (absolute paths) for the folder picker.
    pub folder_bookmarks: Vec<String>,
}

impl WorkspacePrefs {
    /// The named workspaces, folding a legacy single `roots` list into `workspaces["default"]`
    /// when no named workspaces exist yet (so old state files keep their saved folder set).
    pub fn migrated(&self) -> HashMap<String, Vec<String>> {
        if self.workspaces.is_empty() && !self.roots.is_empty() {
            HashMap::from([("default".to_string(), self.roots.clone())])
        } else {
            self.workspaces.clone()
        }
    }
}

/// Repo-page columns + view state.
#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoPagePrefs {
    /// Branch columns (all on by default).
    pub repo_page_columns: RepoPageColumns,
    /// Optional Stashes-tab columns — age / stats (default both on).
    pub repo_page_stash_columns: RepoPageStashColumns,
    /// Bottom info panel shown. Default on.
    pub repo_page_info: bool,
    /// Per-repo+branch base-branch overrides, keyed `"{repo_abs_path}\u{1f}{branch}"` → base ref.
    pub base_overrides: HashMap<String, String>,
    /// Split into branches/worktrees/stashes tabs (off / auto). Default auto.
    pub repo_page_tabs: RepoTabsMode,
    /// Window state: maximized (full-screen) vs restored (docked panel). Default restored.
    pub repo_page_maximized: bool,
    /// In the maximized page, show the tabbed view instead of the flat stacked single view.
    pub repo_page_maximized_tabbed: bool,
    /// Sections collapsed in the flat (stacked) view, by section name.
    pub repo_page_collapsed_sections: Vec<String>,
}

impl Default for RepoPagePrefs {
    fn default() -> Self {
        RepoPagePrefs {
            repo_page_columns: RepoPageColumns::default(),
            repo_page_stash_columns: RepoPageStashColumns::default(),
            repo_page_info: true,
            base_overrides: HashMap::new(),
            repo_page_tabs: RepoTabsMode::Auto,
            repo_page_maximized: false,
            repo_page_maximized_tabbed: false,
            repo_page_collapsed_sections: Vec::new(),
        }
    }
}

/// Result-pane / diff view state.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewPrefs {
    /// Diff modal render style (raw / unified / split). Default raw.
    pub diff_view: DiffView,
    /// Result pane category tab on last exit (diff / tags / branches / commits / files).
    #[serde(deserialize_with = "right_view_tolerant")]
    pub right_view: RightView,
    /// Result pane Diff-category sub-display (log / raw / unified / split). Default log.
    #[serde(deserialize_with = "result_diff_view_tolerant")]
    pub pane_diff_view: ResultDiffView,
}

/// Transient / chrome state that isn't a Settings toggle (last-seen version, active tabs, collapsed
/// sets, UI-layout prefs).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionState {
    /// The app version last run — drives the "What's New" modal after an update.
    pub last_seen_version: String,
    /// Last-active help-modal tab.
    pub help_tab: HelpTab,
    /// Names (or `folder::name` keys) of collapsed groups.
    pub collapsed_groups: Vec<String>,
    /// Relative paths of collapsed folders.
    pub collapsed_folders: Vec<String>,
    /// Section names collapsed in the accordion settings layout.
    pub collapsed_settings: Vec<String>,
    /// Settings modal layout (tabbed / accordion / flat).
    pub settings_layout: SettingsLayout,
    /// Help Design System tab layout (flat / tabbed).
    pub design_layout: DesignLayout,
    /// CLI builder: when to show each flag's help text (always / on-hover / never).
    pub cli_help_mode: CliHelpMode,
    /// Kebab-menu "wrap copied prompt in `cd <repo> && claude '…'`" checkbox.
    pub kebab_session_prefix: bool,
}

/// The legacy FLAT `state.json` schema (every release before the nested v1 schema). Read-only:
/// deserialized from an old file, then remapped into the nested `PersistedState` via `From`. Keeps
/// all the original per-field defaults + tolerant deserializers so old files load identically.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct LegacyFlatState {
    pub columns: ColumnFlags,
    pub info_pinned: bool,
    pub split_ratio: f64,
    #[serde(default = "default_true")]
    pub show_result_panel: bool,
    pub preview_split_ratio: f64,
    #[serde(default = "default_true")]
    pub panel_padding: bool,
    pub icon_style: IconStyle,
    #[serde(default)]
    pub hide_zero_counts: bool,
    pub theme: Theme,
    pub contrast: Contrast,
    pub selection_style: SelectionStyle,
    #[serde(default)]
    pub button_hover_style: ButtonHoverStyle,
    pub settings_layout: SettingsLayout,
    #[serde(default)]
    pub collapsed_settings: Vec<String>,
    #[serde(default)]
    pub favorites: Vec<String>,
    #[serde(default)]
    pub favorites_first: bool,
    #[serde(default)]
    pub folder_bookmarks: Vec<String>,
    #[serde(default)]
    pub hide_folder_lines: bool,
    #[serde(default)]
    pub claude_agent: ClaudeAgent,
    #[serde(default)]
    pub claude_skip_permissions: bool,
    #[serde(default)]
    pub roots: Vec<String>,
    #[serde(default)]
    pub workspaces: HashMap<String, Vec<String>>,
    pub background: Option<Background>,
    #[serde(default, deserialize_with = "sort_column_tolerant")]
    pub sort_column: SortColumn,
    pub sort_dir: SortDir,
    pub help_tab: HelpTab,
    #[serde(default = "default_true")]
    pub grouping_enabled: bool,
    pub collapsed_groups: Vec<String>,
    pub tree_enabled: bool,
    pub collapsed_folders: Vec<String>,
    pub repo_page_columns: RepoPageColumns,
    #[serde(default)]
    pub repo_page_stash_columns: RepoPageStashColumns,
    #[serde(default = "default_true")]
    pub repo_page_info: bool,
    pub base_overrides: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub auto_pull_on_launch: bool,
    #[serde(default = "default_auto_pull_max")]
    pub auto_pull_max_repos: u32,
    pub auto_pull_in_tree: bool,
    #[serde(default = "default_true")]
    pub hover_effects: bool,
    #[serde(default = "default_true")]
    pub show_borders: bool,
    #[serde(default = "default_splitter_hover")]
    pub splitter_mode: SplitterMode,
    #[serde(default)]
    pub changed_row_effect: ChangedRowEffect,
    #[serde(default = "default_tabs_auto")]
    pub repo_page_tabs: RepoTabsMode,
    #[serde(default)]
    pub repo_page_maximized: bool,
    #[serde(default)]
    pub repo_page_maximized_tabbed: bool,
    #[serde(default)]
    pub repo_page_collapsed_sections: Vec<String>,
    #[serde(default)]
    pub dock_ratio: f64,
    #[serde(default)]
    pub branch_check: BranchCheck,
    #[serde(default)]
    pub tooltips: TooltipPrefs,
    #[serde(default)]
    pub kebab_session_prefix: bool,
    #[serde(default)]
    pub design_layout: DesignLayout,
    #[serde(default)]
    pub last_seen_version: String,
    #[serde(default)]
    pub cli_help_mode: CliHelpMode,
    #[serde(default)]
    pub diff_view: DiffView,
    #[serde(default, deserialize_with = "right_view_tolerant")]
    pub right_view: RightView,
    #[serde(default, deserialize_with = "result_diff_view_tolerant")]
    pub pane_diff_view: ResultDiffView,
    #[serde(default)]
    pub info_layout: InfoLayout,
    #[serde(default)]
    pub show_merged_prs: bool,
    #[serde(default)]
    pub auto_update: AutoUpdate,
    #[serde(default)]
    pub update_interval: UpdateInterval,
    #[serde(default)]
    pub last_update_check: i64,
}

impl From<LegacyFlatState> for PersistedState {
    /// Remap a deserialized legacy flat file into the nested schema. Reads the legacy struct's
    /// already-defaulted values (so the `default_true` fields keep their true defaults), and
    /// preserves BOTH `roots` and `workspaces` so the read-time `migrated()` fold is unchanged.
    fn from(legacy: LegacyFlatState) -> Self {
        PersistedState {
            version: SCHEMA_VERSION,
            agent: AgentPrefs {
                claude_agent: legacy.claude_agent,
                claude_skip_permissions: legacy.claude_skip_permissions,
            },
            // New — the perf panel postdates the flat schema entirely, so a legacy file has
            // nothing to say about it and the defaults are the right answer.
            perf: PerfPrefs::default(),
            // New — no legacy equivalent (forks clone under `<root>/forks/`).
            coverage: CoveragePrefs::default(),
            // New in v3 — no legacy equivalent (columns off, name-ascending, relative dates).
            explorer: crate::explorer::ExplorerPrefs::default(),
            interaction: InteractionPrefs {
                hover_effects: legacy.hover_effects,
                changed_row_effect: legacy.changed_row_effect,
            },
            layout: LayoutPrefs {
                panel_padding: legacy.panel_padding,
                show_borders: legacy.show_borders,
                splitter_mode: legacy.splitter_mode,
                branch_check: legacy.branch_check,
                info_layout: legacy.info_layout,
                split_ratio: legacy.split_ratio,
                preview_split_ratio: legacy.preview_split_ratio,
                dock_ratio: legacy.dock_ratio,
                show_result_panel: legacy.show_result_panel,
                info_pinned: legacy.info_pinned,
            },
            lists: ListPrefs {
                grouping_enabled: legacy.grouping_enabled,
                tree_enabled: legacy.tree_enabled,
                hide_folder_lines: legacy.hide_folder_lines,
                sort_column: legacy.sort_column,
                sort_dir: legacy.sort_dir,
                favorites: legacy.favorites,
                favorites_first: legacy.favorites_first,
                columns: legacy.columns,
                hide_zero_counts: legacy.hide_zero_counts,
            },
            pull_requests: PullRequestPrefs { show_merged_prs: legacy.show_merged_prs },
            repo_page: RepoPagePrefs {
                repo_page_columns: legacy.repo_page_columns,
                repo_page_stash_columns: legacy.repo_page_stash_columns,
                repo_page_info: legacy.repo_page_info,
                base_overrides: legacy.base_overrides,
                repo_page_tabs: legacy.repo_page_tabs,
                repo_page_maximized: legacy.repo_page_maximized,
                repo_page_maximized_tabbed: legacy.repo_page_maximized_tabbed,
                repo_page_collapsed_sections: legacy.repo_page_collapsed_sections,
            },
            session: SessionState {
                last_seen_version: legacy.last_seen_version,
                help_tab: legacy.help_tab,
                collapsed_groups: legacy.collapsed_groups,
                collapsed_folders: legacy.collapsed_folders,
                collapsed_settings: legacy.collapsed_settings,
                settings_layout: legacy.settings_layout,
                design_layout: legacy.design_layout,
                cli_help_mode: legacy.cli_help_mode,
                kebab_session_prefix: legacy.kebab_session_prefix,
            },
            sync: SyncPrefs {
                auto_pull_on_launch: legacy.auto_pull_on_launch,
                auto_pull_max_repos: legacy.auto_pull_max_repos,
                auto_pull_in_tree: legacy.auto_pull_in_tree,
                // A pre-v3 flat file predates the parallel-pulls setting → defaults.
                ..SyncPrefs::default()
            },
            theming: ThemingPrefs {
                icon_style: legacy.icon_style,
                theme: legacy.theme,
                background: legacy.background,
                contrast: legacy.contrast,
                selection_style: legacy.selection_style,
                button_hover_style: legacy.button_hover_style,
            },
            tooltips: legacy.tooltips,
            updates: UpdatePrefs {
                auto_update: legacy.auto_update,
                update_interval: legacy.update_interval,
                last_update_check: legacy.last_update_check,
            },
            view: ViewPrefs {
                diff_view: legacy.diff_view,
                right_view: legacy.right_view,
                pane_diff_view: legacy.pane_diff_view,
            },
            workspaces: WorkspacePrefs {
                workspaces: legacy.workspaces,
                roots: legacy.roots,
                folder_bookmarks: legacy.folder_bookmarks,
            },
        }
    }
}

/// Round a ratio to 4 decimals so persisted geometry doesn't carry f64 noise like
/// `0.49333333333333335`. Applied on write only — the load-side clamps stay authoritative.
pub(crate) fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn default_true() -> bool {
    true
}

fn default_auto_pull_max() -> u32 {
    100
}

fn default_splitter_hover() -> SplitterMode {
    SplitterMode::Hover
}

fn default_tabs_auto() -> RepoTabsMode {
    RepoTabsMode::Auto
}

/// Deserialize `sort_column` tolerantly: the removed `"discovery"` value and any unknown
/// string fall back to the default (`Name`) instead of failing the whole-file parse.
fn sort_column_tolerant<'de, D>(deserializer: D) -> Result<SortColumn, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    Ok(match raw.as_str() {
        "branch" => SortColumn::Branch,
        "status" => SortColumn::Status,
        "ahead-behind" => SortColumn::AheadBehind,
        "dirty" => SortColumn::Dirty,
        "last-commit" => SortColumn::LastCommit,
        "worktrees" => SortColumn::Worktrees,
        "branches" => SortColumn::Branches,
        "stashes" => SortColumn::Stashes,
        // "name", removed "discovery", and anything unknown → default.
        _ => SortColumn::Name,
    })
}

/// Deserialize `right_view` tolerantly: the removed `"log"` value (the Result pane's category tab
/// used to include Log as a top-level variant; it's now `Diff`'s own sub-display) and any unknown
/// string fall back to the default (`Diff`) instead of failing the whole-file parse.
fn right_view_tolerant<'de, D>(deserializer: D) -> Result<RightView, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    Ok(match raw.as_str() {
        "tags" => RightView::Tags,
        "branches" => RightView::Branches,
        "commits" => RightView::Commits,
        "files" => RightView::Files,
        // "diff", removed "log", and anything unknown → default.
        _ => RightView::Diff,
    })
}

/// Deserialize `pane_diff_view` tolerantly: any unknown string falls back to the default (`Log`)
/// instead of failing the whole-file parse.
fn result_diff_view_tolerant<'de, D>(deserializer: D) -> Result<ResultDiffView, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    Ok(match raw.as_str() {
        "raw" => ResultDiffView::Raw,
        "unified" => ResultDiffView::Unified,
        "split" => ResultDiffView::Split,
        // "log" and anything unknown → default.
        _ => ResultDiffView::Log,
    })
}

/// Resolve the background tone for a loaded state file. Pre-split files carry only `contrast`,
/// where `Soft` meant a soft everything — so a missing background inherits the contrast level.
pub fn resolve_background(background: Option<Background>, contrast: Contrast) -> Background {
    background.unwrap_or(match contrast {
        Contrast::Soft => Background::Soft,
        Contrast::Normal => Background::Normal,
    })
}

/// The app's config directory (`~/.config/polygit`). On first call this migrates a legacy
/// `~/.config/pull-all` directory (renaming it) so existing state/groups/cache carry over the
/// rename. Shared by `persist`, `groups`, and `cache` so the migration happens exactly once.
pub fn config_dir() -> Option<PathBuf> {
    use std::sync::Once;
    static MIGRATE: Once = Once::new();
    let base = dirs::config_dir()?;
    let new_dir = base.join("polygit");
    MIGRATE.call_once(|| {
        let legacy = base.join("pull-all");
        if legacy.is_dir() && !new_dir.exists() {
            let _ = std::fs::rename(&legacy, &new_dir);
        }
    });
    Some(new_dir)
}

/// v3's nested state file. Kept SEPARATE from the legacy flat `state.json` so the two schemas never
/// collide: v3 reads/writes `state-v3.json`, while pre-v3 builds keep using their own `state.json`.
/// Pinning an older build is therefore non-destructive — each version owns its config file.
pub fn state_path() -> Option<PathBuf> {
    Some(config_dir()?.join("state-v3.json"))
}

/// The legacy flat `state.json` (still owned by pre-v3 builds). v3 reads it ONCE to seed
/// `state-v3.json` on first run, and never writes it.
pub fn legacy_state_path() -> Option<PathBuf> {
    Some(config_dir()?.join("state.json"))
}

/// Whether the raw JSON carries a `version >= 1` key — i.e. it's the NESTED schema. Absent / `0` /
/// unparseable ⇒ treat as the legacy flat schema. Tolerant: a parse error ⇒ `false` ⇒ legacy path
/// ⇒ `"{}"` fallback (never panics).
fn is_versioned(raw: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|value| value.get("version").and_then(serde_json::Value::as_u64))
        .is_some_and(|version| version >= 1)
}

/// Parse raw state.json text into the nested `PersistedState`. Versioned files deserialize directly;
/// legacy flat files go through `LegacyFlatState` → `From`. Any failure falls back to `"{}"` so every
/// serde default applies (notably the `default_true` ones). Pure — no filesystem (so tests are hermetic).
pub(crate) fn parse(raw: &str) -> PersistedState {
    if is_versioned(raw) {
        serde_json::from_str(raw)
            .or_else(|_| serde_json::from_str("{}"))
            .expect("empty object deserializes with serde defaults")
    } else {
        let legacy: LegacyFlatState = serde_json::from_str(raw)
            .or_else(|_| serde_json::from_str("{}"))
            .expect("empty object deserializes with serde defaults");
        PersistedState::from(legacy)
    }
}

/// Load persisted UI state. Prefer v3's `state-v3.json`; if it's absent (first v3 launch), SEED from
/// the legacy flat `state.json` (a pre-v3 build's file) and migrate it — without ever modifying
/// `state.json`, so older builds keep their own config intact. The first `save()` writes `state-v3.json`.
pub fn load() -> PersistedState {
    if let Some(v3) = state_path() {
        if let Ok(raw) = std::fs::read_to_string(&v3) {
            return parse(&raw); // existing v3 file (nested)
        }
    }
    // No state-v3.json yet — seed from the old flat state.json (left untouched), or defaults.
    let legacy = legacy_state_path().and_then(|path| std::fs::read_to_string(&path).ok());
    parse(legacy.as_deref().unwrap_or("{}"))
}

/// Write `contents` to `path` via a sibling temp file + atomic rename so a concurrent reader
/// (or a crash mid-write) never observes a half-written JSON file.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn atomic_write(path: &std::path::Path, contents: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, contents).is_ok() {
        if std::fs::rename(&tmp, path).is_ok() {
            return;
        }
        let _ = std::fs::remove_file(&tmp);
    }
    let _ = std::fs::write(path, contents);
}

/// Persist UI state synchronously, best-effort (errors are ignored).
/// (Unused in the test profile — `AppState::save_state` is stubbed out there.)
#[cfg_attr(test, allow(dead_code))]
pub fn save(state: &PersistedState) {
    let Some(path) = state_path() else {
        return;
    };
    if let Ok(contents) = serde_json::to_string_pretty(state) {
        atomic_write(&path, &contents);
    }
}

/// Latest-wins coalescing write slots for the single background persistence thread.
///
/// Rapid UI toggles (splitter drags, column/setting clicks, fold toggles) overwrite the pending
/// slot in O(1) without touching disk or running JSON serialization on the input/render thread.
/// A single long-lived background worker drains the latest snapshot (zero thread churn — safe
/// under Linux `vm.max_map_count`), and [`flush_sync`] blocks on exit/reload until every queued
/// write has landed on disk.
#[derive(Default)]
struct PendingWrites {
    state: Option<PersistedState>,
    status_cache: Option<crate::cache::StatusCache>,
    pr_cache: Option<crate::pr_cache::PrCache>,
    /// Incremented on every enqueue; `flushed_gen` catches up once the worker finishes writing.
    enqueued_gen: u64,
    flushed_gen: u64,
}

impl PendingWrites {
    fn has_work(&self) -> bool {
        self.state.is_some() || self.status_cache.is_some() || self.pr_cache.is_some()
    }
}

struct PersistWorker {
    pending: std::sync::Mutex<PendingWrites>,
    notify: std::sync::Condvar,
    flushed: std::sync::Condvar,
}

impl PersistWorker {
    fn spawn(
        write_state: fn(&PersistedState),
        write_status: fn(&crate::cache::StatusCache),
        write_pr: fn(&crate::pr_cache::PrCache),
    ) -> std::sync::Arc<Self> {
        let worker = std::sync::Arc::new(Self {
            pending: std::sync::Mutex::new(PendingWrites::default()),
            notify: std::sync::Condvar::new(),
            flushed: std::sync::Condvar::new(),
        });
        let bg = std::sync::Arc::clone(&worker);
        let _ = std::thread::Builder::new().name("polygit-persist".into()).spawn(move || {
            loop {
                let (target_gen, state, status_cache, pr_cache) = {
                    let mut guard = bg.pending.lock().unwrap();
                    while !guard.has_work() {
                        guard = bg.notify.wait(guard).unwrap();
                    }
                    (
                        guard.enqueued_gen,
                        guard.state.take(),
                        guard.status_cache.take(),
                        guard.pr_cache.take(),
                    )
                };
                if let Some(state) = state {
                    write_state(&state);
                }
                if let Some(cache) = status_cache {
                    write_status(&cache);
                }
                if let Some(cache) = pr_cache {
                    write_pr(&cache);
                }
                let mut guard = bg.pending.lock().unwrap();
                if target_gen > guard.flushed_gen {
                    guard.flushed_gen = target_gen;
                }
                bg.flushed.notify_all();
            }
        });
        worker
    }

    fn enqueue_state(&self, state: PersistedState) {
        let mut guard = self.pending.lock().unwrap();
        guard.state = Some(state);
        guard.enqueued_gen += 1;
        self.notify.notify_one();
    }

    fn enqueue_status_cache(&self, cache: crate::cache::StatusCache) {
        let mut guard = self.pending.lock().unwrap();
        guard.status_cache = Some(cache);
        guard.enqueued_gen += 1;
        self.notify.notify_one();
    }

    fn enqueue_pr_cache(&self, cache: crate::pr_cache::PrCache) {
        let mut guard = self.pending.lock().unwrap();
        guard.pr_cache = Some(cache);
        guard.enqueued_gen += 1;
        self.notify.notify_one();
    }

    fn flush_sync(&self) {
        let mut guard = self.pending.lock().unwrap();
        let target = guard.enqueued_gen;
        while guard.flushed_gen < target {
            guard = self.flushed.wait(guard).unwrap();
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
fn global_worker() -> &'static std::sync::Arc<PersistWorker> {
    static WORKER: std::sync::OnceLock<std::sync::Arc<PersistWorker>> = std::sync::OnceLock::new();
    WORKER.get_or_init(|| PersistWorker::spawn(save, crate::cache::save, crate::pr_cache::save))
}

/// Queue `state` for coalesced background persistence (never blocks the main event loop).
#[cfg_attr(test, allow(dead_code))]
pub fn save_async(state: PersistedState) {
    global_worker().enqueue_state(state);
}

/// Queue the status cache for coalesced background persistence.
#[cfg_attr(test, allow(dead_code))]
pub fn save_status_cache_async(cache: crate::cache::StatusCache) {
    global_worker().enqueue_status_cache(cache);
}

/// Queue the PR cache for coalesced background persistence.
#[cfg_attr(test, allow(dead_code))]
pub fn save_pr_cache_async(cache: crate::pr_cache::PrCache) {
    global_worker().enqueue_pr_cache(cache);
}

/// Block until every queued background persistence write has landed on disk (called on exit/reload).
#[cfg_attr(test, allow(dead_code))]
pub fn flush_sync() {
    global_worker().flush_sync();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_inherits_soft_contrast_when_absent() {
        assert_eq!(resolve_background(None, Contrast::Soft), Background::Soft);
        assert_eq!(resolve_background(None, Contrast::Normal), Background::Normal);
    }

    #[test]
    fn explicit_background_wins_over_contrast() {
        assert_eq!(resolve_background(Some(Background::Normal), Contrast::Soft), Background::Normal);
        assert_eq!(resolve_background(Some(Background::Soft), Contrast::Normal), Background::Soft);
    }

    #[test]
    fn legacy_roots_migrate_into_default_workspace() {
        // An OLD flat file (no `version`) with a single `roots` list and no `workspaces` →
        // workspaces["default"]. Goes through the legacy migration path via `parse`.
        let state = parse(r#"{"roots":["/a","/b"]}"#);
        let workspaces = state.workspaces.migrated();
        assert_eq!(workspaces.get("default"), Some(&vec!["/a".to_string(), "/b".to_string()]));
        // Named workspaces present → legacy roots are ignored (no migration).
        let state = parse(r#"{"roots":["/legacy"],"workspaces":{"work":["/x"]}}"#);
        let workspaces = state.workspaces.migrated();
        assert_eq!(workspaces.get("work"), Some(&vec!["/x".to_string()]));
        assert!(!workspaces.contains_key("default"));
        // Neither present → empty.
        assert!(PersistedState::default().workspaces.migrated().is_empty());
    }

    #[test]
    fn old_state_without_background_loads() {
        // A pre-split flat file has no `background` key; the legacy path → None.
        let state = parse(r#"{"contrast":"soft","theme":"dark"}"#);
        assert_eq!(state.theming.background, None);
        assert_eq!(resolve_background(state.theming.background, state.theming.contrast), Background::Soft);
    }

    #[test]
    fn removed_discovery_sort_loads_as_name_without_losing_other_fields() {
        // An old flat file with the removed "discovery" sort must not reset the whole file.
        let state = parse(r#"{"sort_column":"discovery","panel_padding":true,"grouping_enabled":true}"#);
        assert_eq!(state.lists.sort_column, SortColumn::Name);
        assert!(state.layout.panel_padding);
        assert!(state.lists.grouping_enabled);
    }

    #[test]
    fn base_overrides_default_empty_and_round_trip() {
        // An old flat file without the key loads with an empty override map (no panic, no reset).
        let old = parse(r#"{"panel_padding":true}"#);
        assert!(old.repo_page.base_overrides.is_empty());
        assert!(old.layout.panel_padding);
        // A set override round-trips through the NESTED (versioned) serialize → parse path.
        let mut state = PersistedState { version: SCHEMA_VERSION, ..Default::default() };
        state.repo_page.base_overrides.insert("/repo\u{1f}feature".to_string(), "origin/stage".to_string());
        let json = serde_json::to_string(&state).unwrap();
        let back = parse(&json);
        assert_eq!(
            back.repo_page.base_overrides.get("/repo\u{1f}feature").map(String::as_str),
            Some("origin/stage")
        );
    }

    #[test]
    fn sort_column_tolerant_maps_known_and_unknown() {
        let cases = [
            (r#"{"sort_column":"branch"}"#, SortColumn::Branch),
            (r#"{"sort_column":"ahead-behind"}"#, SortColumn::AheadBehind),
            (r#"{"sort_column":"stashes"}"#, SortColumn::Stashes),
            (r#"{"sort_column":"garbage"}"#, SortColumn::Name),
        ];
        for (json, expected) in cases {
            assert_eq!(parse(json).lists.sort_column, expected, "for {json}");
        }
    }

    #[test]
    fn legacy_flat_file_migrates_to_nested() {
        // A representative OLD flat file (no `version`) — values must land in the right sections.
        let flat = r#"{
            "theme":"light","contrast":"normal","split_ratio":0.625,
            "repo_page_info":false,"repo_page_maximized":true,
            "workspaces":{"work":["/x","/y"]},
            "base_overrides":{"repo-x":"origin/main"},
            "last_seen_version":"2.50.0","auto_pull_on_launch":false,"icon_style":"emoji"
        }"#;
        let state = parse(flat);
        assert_eq!(state.version, SCHEMA_VERSION);
        assert_eq!(state.theming.theme, Theme::Light);
        assert_eq!(state.theming.icon_style, IconStyle::Emoji);
        assert_eq!(state.layout.split_ratio, 0.625);
        assert!(!state.repo_page.repo_page_info);
        assert!(state.repo_page.repo_page_maximized);
        assert_eq!(state.workspaces.workspaces.get("work"), Some(&vec!["/x".to_string(), "/y".to_string()]));
        assert_eq!(state.repo_page.base_overrides.get("repo-x").map(String::as_str), Some("origin/main"));
        assert_eq!(state.session.last_seen_version, "2.50.0");
        assert!(!state.sync.auto_pull_on_launch);
    }

    #[test]
    fn versioned_file_loads_directly() {
        // A nested file with `version` deserializes straight through (no legacy remap).
        let mut state = PersistedState { version: SCHEMA_VERSION, ..Default::default() };
        state.theming.theme = Theme::Dark;
        state.sync.auto_pull_max_repos = 250;
        let json = serde_json::to_string(&state).unwrap();
        let back = parse(&json);
        assert_eq!(back.version, SCHEMA_VERSION);
        assert_eq!(back.theming.theme, Theme::Dark);
        assert_eq!(back.sync.auto_pull_max_repos, 250);
    }

    #[test]
    fn empty_object_uses_defaults() {
        // `{}` has no version → legacy path → the `default_true` carry-through must hold.
        let state = parse("{}");
        assert!(state.layout.show_result_panel);
        assert!(state.layout.panel_padding);
        assert!(state.repo_page.repo_page_info);
        assert!(state.sync.auto_pull_on_launch);
        assert!(state.lists.grouping_enabled);
        assert!(state.interaction.hover_effects);
        assert_eq!(state.sync.auto_pull_max_repos, 100);
        // A whole missing section also defaults correctly (sub-struct Default).
        assert_eq!(state.layout.splitter_mode, SplitterMode::Hover);
        assert_eq!(state.repo_page.repo_page_tabs, RepoTabsMode::Auto);
    }

    #[test]
    fn round4_trims_ratio_noise() {
        assert_eq!(round4(0.493_333_333_333_353_5), 0.4933);
        assert_eq!(round4(0.319_148_936_170_212_8), 0.3191);
        assert_eq!(round4(0.4), 0.4);
    }

    /// A file written before the panel existed must load its defaults rather than failing — every
    /// section is `#[serde(default)]` precisely so an older file keeps working.
    #[test]
    fn a_state_file_without_a_perf_section_loads_the_default_placement() {
        let state = parse(r#"{"version":1}"#);
        assert_eq!(state.perf.placement, crate::perf::PlacementPrefs::default());
        assert_eq!(state.perf.graph, crate::perf::GraphPrefs::default());
        assert_eq!(state.perf.placement.corner, crate::perf::Corner::TopRight);
    }

    /// Placement survives the write/read round trip. It is the first absolute cell coordinate this
    /// app persists, so its serialization is worth asserting rather than assuming.
    #[test]
    fn a_perf_placement_survives_a_round_trip() {
        let mut written = PersistedState { version: SCHEMA_VERSION, ..PersistedState::default() };
        written.perf.placement = crate::perf::PlacementPrefs {
            corner: crate::perf::Corner::BottomLeft,
            dx: 7,
            dy: 3,
            default_corner: crate::perf::Corner::BottomRight,
        };
        written.perf.graph = crate::perf::GraphPrefs {
            metric: crate::perf::Metric::Fps,
            window_secs: 300,
            rows: 8,
        };
        let read = parse(&serde_json::to_string(&written).expect("serializes"));
        assert_eq!(read.perf.placement, written.perf.placement);
        assert_eq!(read.perf.graph, written.perf.graph);
    }

    /// An absurd offset — a hand-edited file, or one written by a build with different defaults —
    /// must LOAD as written and be clamped only when it is resolved against a real terminal.
    /// Clamping at load would do it against whatever size this session happens to start at and
    /// write the wrong answer back permanently, which is the bug the corner+offset model exists to
    /// avoid in the first place.
    #[test]
    fn an_absurd_persisted_offset_loads_unclamped_and_is_clamped_only_at_resolve() {
        let state = parse(r#"{"version":1,"perf":{"placement":{"corner":"top_left","dx":60000,"dy":60000}}}"#);
        assert_eq!(state.perf.placement.dx, 60_000, "loaded as written");

        let bounds = ratatui::layout::Rect { x: 0, y: 0, width: 120, height: 40 };
        let rect = state.perf.placement.placement().resolve(bounds, (25, 18));
        assert!(rect.x + rect.width <= bounds.width, "and resolves inside the terminal: {rect:?}");
        assert!(rect.y + rect.height <= bounds.height, "{rect:?}");
    }

    /// A graph window from a future build must not make the ring read past its own history.
    #[test]
    fn an_out_of_range_graph_window_is_clamped_when_used() {
        let state = parse(r#"{"version":1,"perf":{"graph":{"window_secs":65000}}}"#);
        assert_eq!(state.perf.graph.window_secs, 65_000, "loaded as written");
        assert!(state.perf.graph.seconds() <= crate::perf::Series::MAX_SECONDS);
    }

    #[test]
    fn atomic_write_writes_cleanly_without_leaving_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state-v3.json");
        atomic_write(&target, r#"{"version":1}"#);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), r#"{"version":1}"#);
        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "temp file must be renamed away, not left behind");
    }

    #[test]
    fn persist_worker_coalesces_burst_and_flushes_latest_synchronously() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static LAST_VER: AtomicU32 = AtomicU32::new(0);
        static WRITE_COUNT: AtomicU32 = AtomicU32::new(0);

        fn mock_state(state: &PersistedState) {
            // Brief yield so a rapid burst coalesces inside `PendingWrites`.
            std::thread::sleep(std::time::Duration::from_millis(5));
            LAST_VER.store(state.version, Ordering::SeqCst);
            WRITE_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        fn noop_status(_: &crate::cache::StatusCache) {}
        fn noop_pr(_: &crate::pr_cache::PrCache) {}

        LAST_VER.store(0, Ordering::SeqCst);
        WRITE_COUNT.store(0, Ordering::SeqCst);
        let worker = PersistWorker::spawn(mock_state, noop_status, noop_pr);
        for v in 1..=30 {
            worker.enqueue_state(PersistedState { version: v, ..PersistedState::default() });
        }
        worker.flush_sync();
        assert_eq!(LAST_VER.load(Ordering::SeqCst), 30, "latest snapshot must win");
        assert!(
            WRITE_COUNT.load(Ordering::SeqCst) < 30,
            "burst writes must coalesce instead of writing all 30 snapshots"
        );
    }
}
