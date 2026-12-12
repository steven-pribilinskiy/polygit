mod app;
mod author_cache;
mod cache;
mod changelog;
mod clone;
mod commands;
mod coverage;
mod diffview;
mod explorer;
mod fuzzy;
mod git;
mod graph;
mod groups;
mod highlight;
mod keybindings;
mod keymap;
mod layout;
mod perf;
mod persist;
mod plain;
mod pr_cache;
mod profile;
mod relocate;
mod render;
mod select;
mod terminal_input;
mod theme;
mod timeago;
mod treeview;
mod update;
mod worker;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::{Parser, Subcommand};
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use terminal_input::TerminalInput;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal};
use std::collections::HashMap;

use app::{
    point_in, region_hit, AppState, Command as Cmd, ConfirmAction, ConfirmDialog,
    DiffFocus, DiffSource, InfoAction, Leader, PageRow, PageRowKind, Pane,
    RepoStatus, ResultDiffView, RightView, SharedRepoState,
};
use worker::{
    run_all_branches,
    run_all_details, run_branch_stats, run_checkout, run_delete, run_diff_modal, run_load_branches,
    run_diff_modal_file, run_discard_changes, run_discovery, run_drop_stash, run_fetch_releases,
    run_pin_version, run_prepare_discard, run_update_check,
    run_prepare_drop_stash, run_pull_all_branches, run_pull_branch, run_refetch_batch,
    run_all_prs, run_coverage_clone, run_coverage_scan, run_open_pr_web, run_pr_diff, run_pr_view,
    run_pull_request, run_remove_worktree,
    run_author_lookup, run_pulled_details, run_repo_details, run_repo_diff,
    run_repo_page, run_switch_and_pull,
};

/// Current wall-clock time in Unix seconds (for status-cache timestamps). `0` if the clock is
/// before the epoch (never, in practice).
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Interactive polyrepo git dashboard — discover, status, and pull many repos.
#[derive(Parser, Debug)]
#[command(name = "polygit", version, about)]
#[command(args_conflicts_with_subcommands = true)]
struct Cli {
    /// Subcommand (e.g. `ws` to manage workspaces); omit for the default scan.
    #[command(subcommand)]
    command: Option<Commands>,

    /// Directories to pull repos from — each may itself be a single repo. With none, scans the
    /// current directory. (Use `-w <name>` to open a saved workspace instead.)
    dirs: Vec<PathBuf>,

    /// Open a saved workspace by name. With DIRS, (re)defines that workspace as those folders;
    /// a new name with no DIRS starts from the cwd. The folder picker (`A`) edits the active one.
    #[arg(short = 'w', long, value_name = "NAME")]
    workspace: Option<String>,

    /// Maximum concurrent pulls (default: nproc)
    #[arg(short = 'j', long, env = "PULL_JOBS")]
    jobs: Option<usize>,

    /// Max directory depth to scan for repos (1 = immediate subdirs only)
    #[arg(long, value_name = "N", default_value = "16")]
    depth: usize,

    /// Scan only the immediate subdirectories (same as --depth 1)
    #[arg(long)]
    no_recursive: bool,

    /// Force plain streaming output (no TUI)
    #[arg(long)]
    no_tui: bool,

    /// Skip worktree discovery
    #[arg(long)]
    no_worktrees: bool,

    /// Per-pull timeout in seconds (default: 10)
    #[arg(long, env = "PULL_TIMEOUT", default_value = "10")]
    timeout: u64,

    /// Emit a per-repo timing report (slowest first) after the run
    #[arg(long)]
    profile: bool,

    /// Write the profile report to this file instead of stderr
    #[arg(long, value_name = "FILE")]
    profile_out: Option<PathBuf>,

    /// Collect frame/input timings from launch and print the report on exit. `Ctrl+T` toggles the
    /// live overlay at any time; this flag only preloads collection so the first frames are covered.
    #[arg(long)]
    perf: bool,
}

/// Top-level subcommands. New commands slot in here; each gets its own `--help`/`help`.
#[derive(Subcommand, Debug)]
enum Commands {
    /// List every repo with its current branch
    #[command(visible_alias = "ls")]
    List {
        #[command(flatten)]
        scan: commands::ScanArgs,
    },
    /// Show uncommitted changes (`git status --short`) for each dirty repo
    Status {
        #[command(flatten)]
        scan: commands::ScanArgs,
    },
    /// Print the names of repos with uncommitted changes
    Dirty {
        #[command(flatten)]
        scan: commands::ScanArgs,
    },
    /// Show each repo's branch and how far it is ahead/behind its upstream
    Branches {
        #[command(flatten)]
        scan: commands::ScanArgs,
    },
    /// Show disk usage per repo, largest first
    Sizes {
        #[command(flatten)]
        scan: commands::ScanArgs,
    },
    /// Report which repos in each GitHub org/owner under the scan roots aren't cloned locally
    #[command(visible_aliases = ["missing", "cov"])]
    Coverage {
        #[command(flatten)]
        scan: commands::ScanArgs,
        /// Emit JSON instead of the aligned table
        #[arg(long)]
        json: bool,
        /// Restrict the report to a single owner/org
        #[arg(long, value_name = "NAME")]
        org: Option<String>,
        /// Include forks in the missing list (hidden by default)
        #[arg(long)]
        include_forks: bool,
        /// Include archived repos in the missing list (hidden by default)
        #[arg(long)]
        include_archived: bool,
        /// Bypass the cached owner listings and re-query GitHub
        #[arg(long)]
        refresh: bool,
    },
    /// Resolve a selector expression to the repos it picks
    #[command(visible_alias = "sel")]
    Select {
        /// Selector expression, e.g. `tf-* OR topic:x NOT is:archived`. Empty selects everything.
        #[arg(default_value = "")]
        expr: String,
        #[command(flatten)]
        scan: commands::ScanArgs,
        /// Enumerate this owner too, even with nothing cloned from it (repeatable)
        #[arg(long = "owner", value_name = "NAME")]
        owners: Vec<String>,
        /// Widen the selection to every repo sharing a project stem with it
        #[arg(long)]
        with_siblings: bool,
        #[arg(long)]
        include_forks: bool,
        #[arg(long)]
        include_archived: bool,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },

    /// Preview the directory layout a selector + template produce, without touching anything
    Plan {
        /// Selector expression. Empty selects everything.
        #[arg(default_value = "")]
        expr: String,
        #[command(flatten)]
        scan: commands::ScanArgs,
        /// Destination path template, e.g. `{group}/{project}/{repo}`
        #[arg(long, value_name = "TEMPLATE", default_value = "{repo}")]
        layout: String,
        /// Destination root (default: the first scan root)
        #[arg(short = 'o', long, value_name = "DIR")]
        output: Option<PathBuf>,
        /// Name tokens that form a prefix family key
        #[arg(long, value_name = "N", default_value = "1")]
        prefix_depth: usize,
        #[arg(long = "owner", value_name = "NAME")]
        owners: Vec<String>,
        #[arg(long)]
        with_siblings: bool,
        #[arg(long)]
        include_forks: bool,
        #[arg(long)]
        include_archived: bool,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },

    /// Clone the repos a selector picks, into the layout you choose
    Clone {
        /// Selector expression, or a bare owner name. Empty selects everything in scope.
        #[arg(default_value = "")]
        expr: String,
        #[command(flatten)]
        scan: commands::ScanArgs,
        /// Destination path template
        #[arg(long, value_name = "TEMPLATE", default_value = "{repo}")]
        layout: String,
        /// Destination root (default: the first scan root)
        #[arg(short = 'o', long, value_name = "DIR")]
        output: Option<PathBuf>,
        /// Name tokens that form a prefix family key
        #[arg(long, value_name = "N", default_value = "1")]
        prefix_depth: usize,
        #[arg(long = "owner", value_name = "NAME")]
        owners: Vec<String>,
        #[arg(long)]
        with_siblings: bool,
        #[arg(long)]
        include_forks: bool,
        #[arg(long)]
        include_archived: bool,
        #[arg(long)]
        refresh: bool,
        /// Maximum concurrent clones (default: nproc)
        #[arg(short = 'j', long, value_name = "N")]
        jobs: Option<usize>,
        /// Fetch file contents on demand (`--filter=blob:none`) — full history, much faster at scale
        #[arg(long)]
        blobless: bool,
        /// Shallow clone depth. Throwaway clones only — a working repo wants full history
        #[arg(long, value_name = "N")]
        depth_limit: Option<u32>,
        /// Skip repos larger than this (e.g. 2GB); off by default, and every skip is reported
        #[arg(long, value_name = "SIZE")]
        max_size: Option<String>,
        /// Print what would be cloned and exit
        #[arg(long)]
        dry_run: bool,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },

    /// Move already-cloned repos (and their worktrees) into the layout you choose
    Reorg {
        /// Selector expression. Empty selects everything in scope.
        #[arg(default_value = "")]
        expr: String,
        #[command(flatten)]
        scan: commands::ScanArgs,
        /// Destination path template
        #[arg(long, value_name = "TEMPLATE", default_value = "{repo}")]
        layout: String,
        /// Destination root (default: the first scan root)
        #[arg(short = 'o', long, value_name = "DIR")]
        output: Option<PathBuf>,
        #[arg(long, value_name = "N", default_value = "1")]
        prefix_depth: usize,
        #[arg(long = "owner", value_name = "NAME")]
        owners: Vec<String>,
        #[arg(long)]
        with_siblings: bool,
        #[arg(long)]
        include_forks: bool,
        #[arg(long)]
        include_archived: bool,
        #[arg(long)]
        refresh: bool,
        /// Write the old -> new manifest, plus every foreign reference found, to this file
        #[arg(long, value_name = "FILE")]
        emit_moves: Option<PathBuf>,
        /// Proceed even when the move would change which git identity applies
        #[arg(long)]
        allow_identity_change: bool,
        /// Report what would move and exit
        #[arg(long)]
        dry_run: bool,
        #[arg(short = 'y', long)]
        yes: bool,
    },

    /// Your account, orgs and enterprises, with how much of each is cloned locally
    #[command(visible_alias = "owners")]
    Orgs {
        #[command(flatten)]
        scan: commands::ScanArgs,
        #[arg(long)]
        refresh: bool,
    },

    /// Manage saved workspaces — opens an interactive picker; `ws ls` lists them.
    #[command(visible_aliases = ["workspace", "workspaces"])]
    Ws {
        #[command(subcommand)]
        action: Option<WsAction>,
    },
    /// Self-update: download the latest published release and install it over this binary.
    #[command(visible_alias = "upgrade")]
    Update,
}

/// `ws` subcommands.
#[derive(Subcommand, Debug)]
enum WsAction {
    /// List saved workspaces and their folders
    #[command(visible_alias = "list")]
    Ls,
}

#[tokio::main]
async fn main() {
    let exit_code = run().await.unwrap_or_else(|err| {
        eprintln!("error: {err:#}");
        1
    });
    std::process::exit(exit_code);
}

/// Sentinel exit code from the event loop meaning "exec the new binary" (never reaches the OS:
/// `run_tui` intercepts it after restoring the terminal).
const RELOAD_EXIT: i32 = i32::MIN;

/// Spawn the worker for an accepted confirmation dialog (shared by the `y` key and the
/// clickable `[y/enter] yes` button).
fn spawn_confirm_action(app_state: &Arc<Mutex<AppState>>, action: ConfirmAction) {
    let app_state = Arc::clone(app_state);
    match action {
        ConfirmAction::DeleteBranch { repo_idx, branch, force } => {
            tokio::spawn(run_delete(app_state, repo_idx, branch, force));
        }
        ConfirmAction::DropStash { repo_idx, index } => {
            tokio::spawn(run_drop_stash(app_state, repo_idx, index));
        }
        ConfirmAction::RemoveWorktree { repo_idx, path, force } => {
            tokio::spawn(run_remove_worktree(app_state, repo_idx, path, force));
        }
        ConfirmAction::DiscardChanges { repo_idx, path } => {
            tokio::spawn(run_discard_changes(app_state, repo_idx, path));
        }
        ConfirmAction::CheckoutBranch { repo_idx, branch } => {
            tokio::spawn(run_checkout(app_state, repo_idx, branch, true));
        }
        ConfirmAction::ResetSettings => {
            let mut app = app_state.lock().unwrap();
            app.apply_settings_reset();
            app.show_toast("settings reset to defaults".to_string());
        }
        ConfirmAction::PinVersion { version } => {
            tokio::spawn(run_pin_version(app_state, version));
        }
        // The design-system preview: accepting just closes the dialog (already taken by the caller).
        ConfirmAction::Preview => {}
    }
}

/// Watch the running executable's path for a newer build (atomic-rename installs change the
/// file's mtime/length). On a change, raise the update notice; a fresh change re-arms a
/// dismissed one. Polling a single stat every few seconds is negligible.
async fn watch_for_new_build(app_state: Arc<Mutex<AppState>>) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Ok(meta) = tokio::fs::metadata(&exe).await else {
        return;
    };
    let mut last_seen = (meta.len(), meta.modified().ok());
    let mut interval = tokio::time::interval(Duration::from_secs(3));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let Ok(meta) = tokio::fs::metadata(&exe).await else {
            continue; // mid-replace; the next tick sees the new file
        };
        let current = (meta.len(), meta.modified().ok());
        if current != last_seen && meta.len() > 0 {
            last_seen = current;
            let mut app = app_state.lock().unwrap();
            app.update_available = true;
            app.update_dismissed = false;
        }
    }
}

/// Self-update from published GitHub releases — distinct from `watch_for_new_build` (which watches
/// the on-disk binary for a local `make build`). Gated on the `Auto-update` setting; honors the
/// `Update check` cadence via the persisted `last_update_check`, so it spans launches and never
/// hammers GitHub. On a newer release: `Notify` toasts; `Install` downloads + stages it over the
/// binary, after which `watch_for_new_build` raises the usual reload notice (the session is never
/// interrupted — the reload stays a deliberate Ctrl+R).
async fn watch_for_releases(app_state: Arc<Mutex<AppState>>) {
    let Some(target) = crate::update::current_target() else {
        return; // self-install unsupported here (e.g. native Windows) — nothing to do
    };
    let Ok(exe_path) = std::env::current_exe().map(|path| path.display().to_string()) else {
        return;
    };
    // Wake every 30 min; the real throttle is the cadence gate below.
    let mut interval = tokio::time::interval(Duration::from_secs(30 * 60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await; // first tick fires immediately → a check at launch (if due)
        let (policy, cadence, last) = {
            let app = app_state.lock().unwrap();
            (app.auto_update, app.update_interval.secs(), app.last_update_check)
        };
        if policy == crate::app::AutoUpdate::Off {
            continue;
        }
        let now = now_unix();
        if now.saturating_sub(last) < cadence {
            continue; // checked recently enough
        }
        // Network/gh hiccup → try again next wake (the helper only stamps on success). `None` =
        // already on the latest.
        let Ok(Some((version, _))) = worker::fetch_latest_release(&app_state, now).await else {
            continue;
        };
        match policy {
            crate::app::AutoUpdate::Notify => {
                // The persistent notice (top-right, `^R install & reload`) is the durable surface
                // — it stays until acted on or dismissed. The toast is only the nudge for whoever
                // happens to be looking when the check lands.
                let mut app = app_state.lock().unwrap();
                app.show_toast(format!("polygit v{version} available — ^R to install & reload"));
            }
            crate::app::AutoUpdate::Install => {
                if let Err(error) = crate::update::download_and_install(&version, target, &exe_path).await {
                    let mut app = app_state.lock().unwrap();
                    app.show_toast(format!("auto-update to v{version} failed: {error}"));
                }
                // On success the new binary lands at `exe_path`; `watch_for_new_build` notices it
                // and raises the `↺ new build installed` notice (Ctrl+R reloads).
            }
            crate::app::AutoUpdate::Off => {}
        }
    }
}

/// Open a URL in the user's browser via the first available opener, off the UI thread so PATH
/// probing / process spawning never stalls the event loop.
pub(crate) fn open_url(url: &str) {
    let owned = url.to_string();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(move || open_url_blocking(&owned));
    } else {
        open_url_blocking(&owned);
    }
}

fn open_url_blocking(url: &str) {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(browser) = std::env::var("BROWSER") {
        if !browser.is_empty() {
            candidates.push(browser);
        }
    }
    #[cfg(not(windows))]
    candidates.extend(["wslview", "xdg-open", "open"].map(String::from));

    for opener in candidates {
        let spawned = Command::new(&opener)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if spawned.is_ok() {
            return;
        }
    }

    // Native Windows fallback (after any $BROWSER override above): `start` is a cmd builtin,
    // and the empty "" is the required title arg — without it the URL is taken as the window
    // title and nothing opens.
    #[cfg(windows)]
    {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

/// Copy text to the system clipboard off the UI thread so `clip.exe`/`wl-copy`/`xclip`/`pbcopy`
/// and `child.wait()` never stall the event loop.
fn copy_to_clipboard(text: &str) {
    let owned = text.to_string();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(move || copy_to_clipboard_blocking(&owned));
    } else {
        copy_to_clipboard_blocking(&owned);
    }
}

/// `clip.exe` (Windows, reachable under WSL) is tried first and fed **UTF-16LE** — it otherwise
/// mangles non-ASCII (e.g. `•` → `ΓÇó`) because it reads stdin as the OEM code page. The Unix
/// tools take UTF-8.
fn copy_to_clipboard_blocking(text: &str) {
    use std::io::Write;
    // (tool, args, encode_as_utf16le)
    let tools: [(&str, &[&str], bool); 4] = [
        ("clip.exe", &[], true),
        ("wl-copy", &[], false),
        ("xclip", &["-selection", "clipboard"], false),
        ("pbcopy", &[], false),
    ];
    for (tool, args, utf16le) in tools {
        let child = Command::new(tool)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(mut stdin) = child.stdin.take() {
                if utf16le {
                    let bytes: Vec<u8> =
                        text.encode_utf16().flat_map(|unit| unit.to_le_bytes()).collect();
                    let _ = stdin.write_all(&bytes);
                } else {
                    let _ = stdin.write_all(text.as_bytes());
                }
            }
            let _ = child.wait();
            return;
        }
    }
}

/// Replace this process with `exe args` to reload into a freshly-built binary.
/// Unix: `execvp` — never returns on success. Windows has no execvp, so spawn the new
/// process, wait for it, and exit with its code.
#[cfg(unix)]
fn reexec(exe: &std::path::Path, args: &[std::ffi::OsString]) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    Command::new(exe).args(args).exec()
}

#[cfg(windows)]
fn reexec(exe: &std::path::Path, args: &[std::ffi::OsString]) -> std::io::Error {
    match Command::new(exe).args(args).status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(0)),
        Err(e) => e,
    }
}

/// Suspend the TUI, run the selected AI agent (`agent`/`skip_permissions` from Settings) in
/// `path`, then restore the alternate screen and mouse capture. `PULL_CLAUDE_CMD`, when set,
/// overrides the built command verbatim (escape hatch for custom invocations).
fn launch_claude(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    input: &mut TerminalInput,
    path: &std::path::Path,
    agent: app::ClaudeAgent,
    skip_permissions: bool,
) -> Result<()> {
    let command = match std::env::var("PULL_CLAUDE_CMD") {
        Ok(override_cmd) if !override_cmd.is_empty() => override_cmd,
        _ => {
            let mut cmd = agent.binary().to_string();
            if skip_permissions {
                cmd.push(' ');
                cmd.push_str(agent.danger_flag());
            }
            cmd
        }
    };

    input.suspend();
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture)?;
    terminal.show_cursor()?;

    #[cfg(not(windows))]
    {
        // `-i` sources ~/.bashrc so a shell alias for the agent resolves; path is $1 to avoid quoting.
        let script = format!("cd \"$1\" && {command}");
        let _ = Command::new("bash")
            .args(["-ic", &script, "polygit"])
            .arg(path)
            .status();
    }
    // Native Windows: no rc/alias to source — run `command` via pwsh with the child's working
    // directory set to `path`, which avoids any `cd`/quoting.
    #[cfg(windows)]
    {
        let _ = Command::new("pwsh")
            .args(["-NoLogo", "-NoProfile", "-Command", &command])
            .current_dir(path)
            .status();
    }

    enable_raw_mode()?;
    execute!(terminal.backend_mut(), EnterAlternateScreen, EnableMouseCapture)?;
    input.resume()?;
    terminal.clear()?;
    Ok(())
}

/// Whether `lazygit` is on `$PATH` (cheap `--version` probe, run only when `l` is pressed).
fn lazygit_available() -> bool {
    Command::new("lazygit")
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Suspend the TUI, run `lazygit` in `path`, then restore the alternate screen and mouse capture
/// (mirrors `launch_claude`).
fn launch_lazygit(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    input: &mut TerminalInput,
    path: &std::path::Path,
) -> Result<()> {
    input.suspend();
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture)?;
    terminal.show_cursor()?;

    let _ = Command::new("lazygit").arg("--path").arg(path).status();

    enable_raw_mode()?;
    execute!(terminal.backend_mut(), EnterAlternateScreen, EnableMouseCapture)?;
    input.resume()?;
    terminal.clear()?;
    Ok(())
}

/// The synthetic key event a clicked footer hint injects, so a click runs the same handler as
/// the keypress it mirrors.
fn hint_key_event(hint: app::HintKey) -> KeyEvent {
    match hint {
        app::HintKey::Char(ch) => KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
        app::HintKey::Ctrl(ch) => KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL),
        app::HintKey::Enter => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        app::HintKey::ShiftEnter => KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
        app::HintKey::Tab => KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        app::HintKey::Esc => KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    }
}

/// Master-detail: while the restored repo page (panel [4]) is open and the list ([1]) holds focus,
/// keep the panel pointed at the selected repo. A no-op when the page is maximized, the panel is
/// focused (so its own keys drive it), or the selection isn't a repo.
fn maybe_follow_repo_page(app: &mut AppState) {
    if app.repo_page.is_some() && app.maximized.is_none() && app.focus == Pane::List {
        if let Some(idx) = app.selected_repo_index() {
            app.retarget_repo_page(idx);
        }
    }
}

/// Rows the plain mouse wheel scrolls the repo list per notch (Alt+wheel moves the selection
/// instead, one step per notch).
const WHEEL_LIST_STEP: isize = 3;

/// Wheel step for a scroll event, scaled by modifier keys: Ctrl/Alt → a full `page`, Shift → 5×
/// the `base` step, otherwise `base`. (Some terminals don't report Shift on the wheel, hence Alt
/// also stands in for a fast jump.)
fn wheel_step(modifiers: KeyModifiers, base: usize, page: usize) -> usize {
    if modifiers.contains(KeyModifiers::CONTROL) || modifiers.contains(KeyModifiers::ALT) {
        page.max(1)
    } else if modifiers.contains(KeyModifiers::SHIFT) {
        base.saturating_mul(5)
    } else {
        base
    }
}

/// Map a `1`/`2`/`3`/`4` digit to its pane (stable numbering — see `Pane::number`).
fn pane_for_digit(digit: char) -> Pane {
    match digit {
        '1' => Pane::List,
        '2' => Pane::Info,
        '3' => Pane::Result,
        _ => Pane::RepoPage,
    }
}

/// Pop the keyboard enhancement flags pushed by `push_key_enhancement`.
/// Apply a command triggered by key OR by clicking its status-bar hint. Returns
/// `Some(exit_code)` when the command should quit the app. `pending_claude`/`pending_lazygit`
/// are the event loop's suspend-to-launch slots (picked up at the top of the next iteration).
/// A cursor-anchored dwell tooltip (a 1×1 anchor at the cursor, preferring to sit above it). Used
/// for settings rows, help links, and footer commands; column headers carry their own anchor/side.
fn cursor_tip(cursor: Option<(u16, u16)>, text: String) -> Option<app::HoverTip> {
    cursor.map(|(col, row)| app::HoverTip {
        text,
        anchor: Rect { x: col, y: row, width: 1, height: 1 },
        placement: tui_pick::Placement::top_center(),
        flip: true,
        hide_column: None,
    })
}

/// Run the kebab menu's currently-highlighted action. Mutates `app` + the loop's pending/queue
/// state, mirroring the equivalent top-level hotkeys. Toggling the session-prefix checkbox keeps the
/// menu open (rebuilds its items); every other action closes it.
fn kebab_activate(
    app: &mut AppState,
    retry_queue: &mut Vec<usize>,
    pending_claude: &mut Option<std::path::PathBuf>,
    pending_lazygit: &mut Option<std::path::PathBuf>,
    pending_coverage: &mut bool,
) -> Option<usize> {
    let menu = app.kebab.as_ref()?;
    let idx = menu.repo_idx;
    let item = menu.items.get(menu.selected)?;
    if !item.enabled {
        return None;
    }
    let data = item.data.clone();
    match item.action {
        app::KebabAction::ToggleFavorite => {
            app.toggle_favorite(idx);
            app.open_kebab(idx); // rebuild so the ★/☆ label updates
        }
        app::KebabAction::SwitchBase => {
            if let Some(base) = data {
                app.pending_switch.push((idx, base));
            }
            app.close_kebab();
        }
        app::KebabAction::CopySwitchCommand => {
            if let Some(command) = data {
                app.show_copy_toast(&command);
                app.close_kebab();
                copy_to_clipboard(&command);
            }
        }
        app::KebabAction::Checkout => {
            app.close_kebab();
            app.open_branch_picker(idx);
            return Some(idx); // caller spawns the async branch load
        }
        app::KebabAction::ToggleSessionPrefix => {
            app.kebab_session_prefix = !app.kebab_session_prefix;
            app.save_state();
            app.open_kebab(idx); // rebuild so the checkbox label updates
            if let Some(menu) = app.kebab.as_mut() {
                // Keep the highlight on the checkbox row — found by action, not a magic index (the
                // gone-upstream switch items prepend rows and would shift a hardcoded position).
                if let Some(pos) = menu
                    .items
                    .iter()
                    .position(|item| item.action == app::KebabAction::ToggleSessionPrefix)
                {
                    menu.selected = pos;
                }
            }
        }
        app::KebabAction::CopyCleanupPrompt => {
            let text = app.kebab_copy_text(idx);
            app.show_copy_toast(&text);
            app.close_kebab();
            copy_to_clipboard(&text);
        }
        app::KebabAction::Claude => {
            *pending_claude = Some(app.repos[idx].lock().unwrap().path.clone());
            app.close_kebab();
        }
        app::KebabAction::Lazygit => {
            *pending_lazygit = Some(app.repos[idx].lock().unwrap().path.clone());
            app.close_kebab();
        }
        app::KebabAction::Diff => {
            app.close_kebab();
            app.toggle_diff_view();
        }
        app::KebabAction::OpenCoverage => {
            app.close_kebab();
            let roots = app.root_dirs.clone();
            let depth = app.discovery_max_depth;
            app.open_coverage(roots, depth);
            *pending_coverage = true;
        }
        app::KebabAction::Refetch => {
            if app.repos[idx].lock().unwrap().status.is_terminal() {
                retry_queue.push(idx);
            }
            app.close_kebab();
        }
        app::KebabAction::OpenRemote => {
            let url = app.repos[idx].lock().unwrap().remote_url.clone();
            app.close_kebab();
            if let Some(url) = url {
                open_url(&url);
            }
        }
        app::KebabAction::Explore => {
            app.close_kebab();
            app.open_explorer(idx);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn dispatch_command(
    command: Cmd,
    app: &mut AppState,
    retry_queue: &mut Vec<usize>,
    pending_claude: &mut Option<std::path::PathBuf>,
    pending_lazygit: &mut Option<std::path::PathBuf>,
    pending_pr_view: &mut Option<usize>,
    pending_pr_web: &mut Option<usize>,
    pending_repaint: &mut bool,
) -> Option<i32> {
    match command {
        Cmd::Retry => {
            if let Some(repos) = app.selected_header_repos() {
                // A folder/group header is selected → retry the retryable repos it covers.
                let scoped: Vec<usize> = repos
                    .into_iter()
                    .filter(|&idx| app.repos[idx].lock().unwrap().status.is_retryable())
                    .collect();
                retry_queue.extend(scoped);
            } else if let Some(idx) = app.selected_repo_index() {
                if app.repos[idx].lock().unwrap().status.is_retryable() {
                    retry_queue.push(idx);
                }
            }
        }
        Cmd::RetryAll => retry_queue.extend(app.retryable_repos()),
        Cmd::Refetch => {
            if let Some(repos) = app.selected_header_repos() {
                // A folder/group header is selected → re-pull every repo it covers (not running).
                let scoped: Vec<usize> = repos
                    .into_iter()
                    .filter(|&idx| !app.repos[idx].lock().unwrap().status.is_running())
                    .collect();
                retry_queue.extend(scoped);
            } else if let Some(idx) = app.selected_repo_index() {
                if app.repos[idx].lock().unwrap().status.is_terminal() {
                    retry_queue.push(idx);
                }
            }
        }
        Cmd::RefetchAll => retry_queue.extend(app.refetchable_repos()),
        Cmd::Info => {
            app.info_pinned = !app.info_pinned;
        }
        Cmd::ToggleResultPanel => app.toggle_result_panel(),
        Cmd::Help => app.open_help(),
        Cmd::OpenPage => app.open_repo_page(),
        Cmd::LeaderCancel => app.pending_leader = None,
        Cmd::ResultOverlay => {
            app.result_overlay = !app.result_overlay;
        }
        Cmd::FocusToggle => app.cycle_focus(true),
        Cmd::SplitNarrow => app.adjust_split(-0.03),
        Cmd::SplitWiden => app.adjust_split(0.03),
        Cmd::GroupingToggle => app.toggle_grouping_view(),
        Cmd::FavoritesFirst => app.toggle_favorites_first(),
        Cmd::TreeToggle => app.toggle_tree_view(),
        Cmd::FoldCollapseAll => app.collapse_all(),
        Cmd::FoldExpandAll => app.expand_all(),
        Cmd::FoldExpandSubtree => app.expand_subtree(),
        Cmd::ToggleGroupCollapsed(group_idx) => app.toggle_group_collapsed(group_idx, None),
        Cmd::DiffView => app.cycle_result_diff_view(),
        Cmd::CycleResultCategory => app.cycle_result_category(),
        Cmd::SetResultCategory(view) => app.set_result_category(view),
        Cmd::SetResultDiffView(style) => app.set_result_diff_view(style),
        Cmd::Claude => {
            if let Some(idx) = app.selected_repo_index() {
                *pending_claude = Some(app.repos[idx].lock().unwrap().path.clone());
            }
        }
        Cmd::Lazygit => {
            if let Some(idx) = app.selected_repo_index() {
                *pending_lazygit = Some(app.repos[idx].lock().unwrap().path.clone());
            }
        }
        Cmd::Explore => app.open_explorer_selected(),
        Cmd::OpenRemote => {
            let url = app
                .selected_repo_index()
                .and_then(|idx| app.repos[idx].lock().unwrap().remote_url.clone());
            if let Some(url) = url {
                open_url(&url);
            }
        }
        Cmd::OpenFinder => app.open_finder(),
        Cmd::OpenPr => {
            if let Some(idx) = app.selected_repo_index() {
                *pending_pr_view = Some(idx);
            }
        }
        Cmd::OpenPrWeb => {
            if let Some(idx) = app.selected_repo_index() {
                *pending_pr_web = Some(idx);
            }
        }
        Cmd::CopyPath => {
            if let Some(idx) = app.selected_repo_index() {
                let path = app.repos[idx].lock().unwrap().path.display().to_string();
                app.show_copy_toast(&path);
                copy_to_clipboard(&path);
            }
        }
        Cmd::CopyRemote => {
            let url = app
                .selected_repo_index()
                .and_then(|idx| app.repos[idx].lock().unwrap().remote_url.clone());
            if let Some(url) = url {
                app.show_copy_toast(&url);
                copy_to_clipboard(&url);
            }
        }
        Cmd::Settings => app.open_settings(),
        Cmd::Repaint => *pending_repaint = true,
        Cmd::ShowBuildInfo => app.open_build_info(),
        Cmd::ShowChangelog => app.open_changelog(false),
        Cmd::NavDown => {
            app.nav_down();
        }
        Cmd::NavUp => {
            app.nav_up();
        }
        Cmd::NavLeft => {
            app.nav_left();
        }
        Cmd::NavRight => {
            app.nav_right();
        }
        Cmd::SwitchToBase => {
            // The `⎇ switch & pull` chip / `S` key: switch the selected repo to its top suggested
            // base branch and pull. No-op when there's no gone-upstream suggestion.
            if let Some(idx) = app.selected_repo_index() {
                let top = app.repos[idx].lock().unwrap().switch_targets().into_iter().next();
                if let Some(base) = top {
                    app.pending_switch.push((idx, base));
                }
            }
        }
        Cmd::Quit => {
            return Some(if app.all_done {
                let failed = app
                    .repos
                    .iter()
                    .any(|repo| repo.lock().unwrap().status.is_failed());
                i32::from(failed)
            } else {
                2
            });
        }
    }
    None
}

/// Build the confirm dialog for clearing/deleting a repo-page row. Returns None for the HEAD
/// branch (which can't be deleted); the danger flag scales the dialog's severity.
fn confirm_for_row(repo_idx: usize, row: &PageRow) -> Option<ConfirmDialog> {
    match row.kind {
        // Stash drops are routed through run_prepare_drop_stash (to list the stash's files).
        PageRowKind::Stash => None,
        // Commits and tags are read-only — nothing to delete/discard.
        PageRowKind::Commit | PageRowKind::Tag => None,
        PageRowKind::Worktree => {
            let mut message = format!("Remove worktree {}?", row.path.display());
            if row.dirty {
                message.push_str(" Uncommitted changes will be LOST.");
            }
            Some(ConfirmDialog::simple(
                message,
                ConfirmAction::RemoveWorktree {
                    repo_idx,
                    path: row.path.clone(),
                    force: row.dirty,
                },
                row.dirty,
            ))
        }
        PageRowKind::Branch if row.is_head => None,
        PageRowKind::Branch if row.deletable => Some(ConfirmDialog::simple(
            format!("Delete branch '{}'?", row.branch),
            ConfirmAction::DeleteBranch {
                repo_idx,
                branch: row.branch.clone(),
                force: false,
            },
            false,
        )),
        PageRowKind::Branch => Some(ConfirmDialog::simple(
            format!(
                "Force-delete unmerged branch '{}'? Unmerged commits will be lost.",
                row.branch
            ),
            ConfirmAction::DeleteBranch {
                repo_idx,
                branch: row.branch.clone(),
                force: true,
            },
            true,
        )),
    }
}

/// `polygit update` / `upgrade`: fetch the newest published release and, if it's newer than this
/// build, download + install it over the running binary. Headless (prints + exits) — the same
/// install path as the in-app version picker, always targeting the latest. See Help → CLI / About.
async fn run_self_update() -> Result<i32> {
    let current = env!("CARGO_PKG_VERSION");
    let Some(target) = crate::update::current_target() else {
        eprintln!(
            "self-update isn't supported on this platform (native Windows → run under WSL, or \
             reinstall via the install script)."
        );
        return Ok(1);
    };
    let exe = std::env::current_exe()
        .map_err(|err| anyhow::anyhow!("can't resolve the running executable: {err}"))?
        .display()
        .to_string();
    println!("polygit v{current} — checking GitHub for a newer release…");
    let releases = crate::update::fetch_releases().await?;
    let Some((latest, date)) = releases.first() else {
        println!("no releases found.");
        return Ok(0);
    };
    match crate::changelog::version_cmp(latest, current) {
        std::cmp::Ordering::Greater => {
            println!("installing v{latest} ({date}) over {exe}…");
            crate::update::download_and_install(latest, target, &exe).await?;
            println!("✓ updated to v{latest} — restart polygit to run it.");
            Ok(0)
        }
        std::cmp::Ordering::Equal => {
            println!("✓ already on the latest release (v{current}).");
            Ok(0)
        }
        std::cmp::Ordering::Less => {
            println!("you're ahead of the latest release (local v{current} > published v{latest}).");
            Ok(0)
        }
    }
}

/// Run a coverage-panel command named by a footer chip. Shared with the key handler so a click and
/// its key can never drift apart.
fn coverage_hint_action(
    app: &mut AppState,
    key: crate::app::HintKey,
    pending_coverage: &mut bool,
    pending_coverage_clone: &mut bool,
) {
    match key {
        crate::app::HintKey::Char(' ') => app.coverage_toggle_check(),
        crate::app::HintKey::Char('a') => app.coverage_set_all(true),
        crate::app::HintKey::Tab => app.coverage_cycle_tab(true),
        crate::app::HintKey::Char('/') => {
            if let Some(state) = app.coverage_modal.as_mut() {
                state.filter_focused = true;
            }
        }
        crate::app::HintKey::Char('f') => app.coverage_toggle_forks(),
        crate::app::HintKey::Char('x') => app.coverage_toggle_archived(),
        crate::app::HintKey::Char('+') => app.coverage_owner_prompt(),
        crate::app::HintKey::Char('s') => {
            let (col, row) = app.coverage_axis_anchor();
            app.open_dropdown(crate::app::DropdownKind::CoverageAxis, col, row);
        }
        crate::app::HintKey::Char('S') => app.coverage_toggle_siblings(),
        crate::app::HintKey::Char('c') => {
            if app.coverage_modal.as_ref().is_some_and(|state| state.cloning) {
                app.show_toast("Clone already in progress");
            } else if app
                .coverage_modal
                .as_ref()
                .map(|state| state.checked_missing().len())
                .unwrap_or(0)
                == 0
            {
                app.show_toast("No missing repos selected — press space to select");
            } else {
                *pending_coverage_clone = true;
            }
        }
        crate::app::HintKey::Char('r') => {
            app.coverage_refresh();
            *pending_coverage = true;
        }
        crate::app::HintKey::Esc => app.close_coverage(),
        _ => {}
    }
}


async fn run() -> Result<i32> {
    // Custom top-level help (sectioned, aliases dimmed). Only the bare `--help`/`-h`/`help` forms;
    // `polygit <command> --help` still falls through to clap's per-command help.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if matches!(argv.as_slice(), [only] if matches!(only.as_str(), "-h" | "--help" | "help")) {
        commands::print_help();
        return Ok(0);
    }

    let cli = Cli::parse();

    // `-j` / `PULL_JOBS` when given (>0); the TUI resolves the actual cap from this + the persisted
    // setting, the plain/report paths fall back to all cores.
    let jobs_override = cli.jobs.filter(|&jobs| jobs > 0);
    let max_jobs = jobs_override.unwrap_or_else(num_cpus::get);
    // Recursive scanning is the default; `--no-recursive` (or `--depth 1`) restores the legacy
    // single-level scan. `--depth 0` is meaningless, so floor it at 1.
    let max_depth = if cli.no_recursive { 1 } else { cli.depth.max(1) };
    let use_tui = !cli.no_tui && io::stderr().is_terminal();
    let profiling = profile::profile_enabled(cli.profile);

    // Subcommands.
    match &cli.command {
        Some(Commands::List { scan }) => return run_report(scan, commands::run_list).await,
        Some(Commands::Status { scan }) => return run_report(scan, commands::run_status).await,
        Some(Commands::Dirty { scan }) => return run_report(scan, commands::run_dirty).await,
        Some(Commands::Branches { scan }) => return run_report(scan, commands::run_branches).await,
        Some(Commands::Sizes { scan }) => return run_report(scan, commands::run_sizes).await,
        Some(Commands::Coverage { scan, json, org, include_forks, include_archived, refresh }) => {
            let (roots, _) = resolve_roots(&scan.dirs, scan.workspace.as_deref())?;
            return commands::run_coverage(
                roots,
                scan.max_depth(),
                commands::CoverageOpts {
                    json: *json,
                    org: org.clone(),
                    include_forks: *include_forks,
                    include_archived: *include_archived,
                    refresh: *refresh,
                },
            )
            .await;
        }
        Some(Commands::Select {
            expr,
            scan,
            owners,
            with_siblings,
            include_forks,
            include_archived,
            refresh,
            json,
        }) => {
            let (roots, _) = resolve_roots(&scan.dirs, scan.workspace.as_deref())?;
            return commands::run_select(
                roots,
                scan.max_depth(),
                commands::SelectOpts {
                    expr: expr.clone(),
                    owners: owners.clone(),
                    with_siblings: *with_siblings,
                    include_forks: *include_forks,
                    include_archived: *include_archived,
                    refresh: *refresh,
                    json: *json,
                },
            )
            .await;
        }
        Some(Commands::Plan {
            expr,
            scan,
            layout,
            output,
            prefix_depth,
            owners,
            with_siblings,
            include_forks,
            include_archived,
            refresh,
            json,
        }) => {
            let (roots, _) = resolve_roots(&scan.dirs, scan.workspace.as_deref())?;
            return commands::run_plan(
                roots,
                scan.max_depth(),
                commands::PlanOpts {
                    select: commands::SelectOpts {
                        expr: expr.clone(),
                        owners: owners.clone(),
                        with_siblings: *with_siblings,
                        include_forks: *include_forks,
                        include_archived: *include_archived,
                        refresh: *refresh,
                        json: *json,
                    },
                    layout: layout.clone(),
                    output: output.clone(),
                    prefix_depth: *prefix_depth,
                },
            )
            .await;
        }
        Some(Commands::Clone {
            expr,
            scan,
            layout,
            output,
            prefix_depth,
            owners,
            with_siblings,
            include_forks,
            include_archived,
            refresh,
            jobs,
            blobless,
            depth_limit,
            max_size,
            dry_run,
            yes,
        }) => {
            let (roots, _) = resolve_roots(&scan.dirs, scan.workspace.as_deref())?;
            return commands::run_clone_command(
                roots,
                scan.max_depth(),
                commands::CloneCmdOpts {
                    plan: commands::PlanOpts {
                        select: commands::SelectOpts {
                            expr: expr.clone(),
                            owners: owners.clone(),
                            with_siblings: *with_siblings,
                            include_forks: *include_forks,
                            include_archived: *include_archived,
                            refresh: *refresh,
                            json: false,
                        },
                        layout: layout.clone(),
                        output: output.clone(),
                        prefix_depth: *prefix_depth,
                    },
                    jobs: *jobs,
                    blobless: *blobless,
                    depth: *depth_limit,
                    max_size: max_size.clone(),
                    yes: *yes,
                    dry_run: *dry_run,
                },
            )
            .await;
        }
        Some(Commands::Reorg {
            expr,
            scan,
            layout,
            output,
            prefix_depth,
            owners,
            with_siblings,
            include_forks,
            include_archived,
            refresh,
            emit_moves,
            allow_identity_change,
            dry_run,
            yes,
        }) => {
            let (roots, _) = resolve_roots(&scan.dirs, scan.workspace.as_deref())?;
            return commands::run_reorg(
                roots,
                scan.max_depth(),
                commands::ReorgOpts {
                    plan: commands::PlanOpts {
                        select: commands::SelectOpts {
                            expr: expr.clone(),
                            owners: owners.clone(),
                            with_siblings: *with_siblings,
                            include_forks: *include_forks,
                            include_archived: *include_archived,
                            refresh: *refresh,
                            json: false,
                        },
                        layout: layout.clone(),
                        output: output.clone(),
                        prefix_depth: *prefix_depth,
                    },
                    yes: *yes,
                    dry_run: *dry_run,
                    allow_identity_change: *allow_identity_change,
                    emit_moves: emit_moves.clone(),
                },
            )
            .await;
        }
        Some(Commands::Orgs { scan, refresh }) => {
            let (roots, _) = resolve_roots(&scan.dirs, scan.workspace.as_deref())?;
            return commands::run_orgs(roots, scan.max_depth(), *refresh).await;
        }
        Some(Commands::Update) => return run_self_update().await,
        Some(Commands::Ws { action }) => match action {
            Some(WsAction::Ls) => return list_workspaces(),
            None => {
                // The picker is interactive — fall back to a printed list without a TTY.
                if !use_tui {
                    return list_workspaces();
                }
                return match pick_workspace()? {
                    Some((name, roots)) => {
                        run_tui(
                            roots,
                            Some(name),
                            jobs_override,
                            max_depth,
                            cli.timeout,
                            cli.no_worktrees,
                            profiling,
                            cli.profile_out,
                            cli.perf,
                        )
                        .await
                    }
                    None => Ok(0),
                };
            }
        },
        None => {}
    }

    // Default run: the CLI dirs (or the cwd), or a named workspace via `-w`.
    let (roots, active_workspace) = resolve_roots(&cli.dirs, cli.workspace.as_deref())?;

    if !use_tui {
        return plain::run_plain(
            &roots,
            max_jobs,
            max_depth,
            cli.timeout,
            cli.no_worktrees,
            profiling,
            cli.profile_out.as_deref(),
        )
        .await;
    }

    run_tui(
        roots,
        active_workspace,
        jobs_override,
        max_depth,
        cli.timeout,
        cli.no_worktrees,
        profiling,
        cli.profile_out,
        cli.perf,
    )
    .await
}

/// Resolve the scan roots for a headless report subcommand and run its handler.
async fn run_report<Run, Fut>(scan: &commands::ScanArgs, run: Run) -> Result<i32>
where
    Run: FnOnce(Vec<PathBuf>, usize) -> Fut,
    Fut: std::future::Future<Output = Result<i32>>,
{
    let (roots, _) = resolve_roots(&scan.dirs, scan.workspace.as_deref())?;
    run(roots, scan.max_depth()).await
}

/// Resolve the launch roots and the active workspace name (canonicalized + deduped, order
/// preserved). With `-w <name>`: open that workspace's saved folders, or — when DIRS are given —
/// (re)define it as those. Without `-w`: just the CLI dirs, else the cwd; never a saved workspace.
/// A brand-new / emptied workspace seeds from the cwd so there's something to scan.
fn resolve_roots(
    cli_dirs: &[PathBuf],
    workspace: Option<&str>,
) -> Result<(Vec<PathBuf>, Option<String>)> {
    let mut out: Vec<PathBuf> = Vec::new();
    let add = |path: PathBuf, out: &mut Vec<PathBuf>| {
        let abs = std::fs::canonicalize(&path).unwrap_or(path);
        if !out.contains(&abs) {
            out.push(abs);
        }
    };
    for dir in cli_dirs {
        add(dir.clone(), &mut out);
    }
    match workspace {
        Some(name) => {
            if out.is_empty() {
                if let Some(roots) = crate::persist::load().workspaces.migrated().get(name) {
                    for root in roots {
                        add(PathBuf::from(root), &mut out);
                    }
                }
            }
            if out.is_empty() {
                out.push(std::env::current_dir()?);
            }
            Ok((out, Some(name.to_string())))
        }
        None => {
            if out.is_empty() {
                out.push(std::env::current_dir()?);
            }
            Ok((out, None))
        }
    }
}

/// Print the saved workspaces (name → folders) to stdout. Used by `ws ls` and as the no-TTY
/// fallback for the `ws` picker.
fn list_workspaces() -> Result<i32> {
    let workspaces = crate::persist::load().workspaces.migrated();
    if workspaces.is_empty() {
        println!("No saved workspaces yet.");
        println!("Create one:  polygit -w <name> <dir>...");
        return Ok(0);
    }
    let mut names: Vec<&String> = workspaces.keys().collect();
    names.sort();
    println!("Saved workspaces — open with `polygit -w <name>` or pick with `polygit ws`:\n");
    for name in names {
        let roots = &workspaces[name];
        let plural = if roots.len() == 1 { "" } else { "s" };
        println!("  {name}  ({} folder{plural})", roots.len());
        for root in roots {
            println!("      {root}");
        }
    }
    Ok(0)
}

/// Interactive workspace picker (`polygit ws`): a full-screen list of saved workspaces. Returns the
/// chosen `(name, roots)`, or `None` if cancelled / none saved.
fn pick_workspace() -> Result<Option<(String, Vec<PathBuf>)>> {
    let workspaces = crate::persist::load().workspaces.migrated();
    if workspaces.is_empty() {
        list_workspaces()?;
        return Ok(None);
    }
    let mut names: Vec<String> = workspaces.keys().cloned().collect();
    names.sort();

    enable_raw_mode()?;
    let mut input = TerminalInput::open(tuilith::background::Reading {
        mode: tuilith::theme::Mode::Dark,
        source: tuilith::background::Source::Nobody,
    })?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

    let mut selected = 0usize;
    let outcome = loop {
        terminal.draw(|frame| render_workspace_picker(frame, &names, &workspaces, selected))?;
        if let Some(Event::Key(key)) = input.next(Duration::from_secs(60))? {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => break None,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break None,
                KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    if selected + 1 < names.len() {
                        selected += 1;
                    }
                }
                KeyCode::Home | KeyCode::Char('g') => selected = 0,
                KeyCode::End | KeyCode::Char('G') => selected = names.len().saturating_sub(1),
                KeyCode::Enter => {
                    let name = names[selected].clone();
                    let roots = workspaces[&name].iter().map(PathBuf::from).collect();
                    break Some((name, roots));
                }
                _ => {}
            }
        }
    };

    drop(input);
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    Ok(outcome)
}

/// Draw the `ws` picker: a bordered, centered list of workspace names with their folder counts.
fn render_workspace_picker(
    frame: &mut Frame,
    names: &[String],
    workspaces: &HashMap<String, Vec<String>>,
    selected: usize,
) {
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, ListState};

    let full = frame.area();
    let width = full.width.min(80);
    let height = full.height.min(names.len() as u16 + 4).max(5);
    let area = Rect {
        x: full.x + (full.width.saturating_sub(width)) / 2,
        y: full.y + (full.height.saturating_sub(height)) / 2,
        width,
        height,
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" polygit · pick a workspace ")
        .title_bottom(Line::from(Span::styled(
            " ↑↓ move · enter open · esc cancel ",
            Style::default().fg(Color::DarkGray),
        )));

    let items: Vec<ListItem> = names
        .iter()
        .map(|name| {
            let count = workspaces.get(name).map_or(0, Vec::len);
            let plural = if count == 1 { "" } else { "s" };
            ListItem::new(Line::from(vec![
                Span::styled(name.clone(), Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(format!("  ({count} folder{plural})"), Style::default().fg(Color::DarkGray)),
            ]))
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶ ");

    let mut state = ListState::default();
    state.select(Some(selected));
    frame.render_stateful_widget(list, area, &mut state);
}

/// TUI entry point: sets up terminal, runs the event loop, and restores on exit.
#[allow(clippy::too_many_arguments)]
async fn run_tui(
    roots: Vec<PathBuf>,
    active_workspace: Option<String>,
    jobs_override: Option<usize>,
    max_depth: usize,
    timeout_secs: u64,
    no_worktrees: bool,
    profiling: bool,
    profile_out: Option<PathBuf>,
    perf_from_launch: bool,
) -> Result<i32> {
    // Repos stream in from the recursive walker (see `run_discovery` below); the list starts
    // empty and grows as the scan progresses, so there's no up-front discovery wait.

    // Detect the terminal background for Theme::Auto — must happen before raw mode /
    // the alternate screen (the OSC query reads its reply from the tty itself).
    let reading = tuilith::background::read();
    let auto_dark = reading.mode == tuilith::theme::Mode::Dark;

    let app_state = Arc::new(Mutex::new(AppState::new(Vec::new(), jobs_override, auto_dark)));
    app_state.lock().unwrap().auto_source = reading.source;
    // The setting (or `-j`) resolved to this many workers; the rest of setup uses the resolved value.
    let max_jobs = app_state.lock().unwrap().max_jobs;
    // Persist the current version now so the "What's New" modal (raised when this build is newer
    // than the last-seen one) doesn't re-pop on the next launch even if nothing else is saved.
    app_state.lock().unwrap().save_state();
    // Load group definitions (optional, user-edited) + the dynamic-membership cache.
    let (groups_config, groups_config_error) = groups::load_config();
    let groups_cache = groups::load_cache();
    let icon_style = {
        let mut app = app_state.lock().unwrap();
        // The scanned roots drive the tree forest; an active workspace persists them by name.
        app.root_dirs = roots.clone();
        app.active_workspace = active_workspace;
        // Capture discovery settings so the picker can scan a runtime-added root the same way.
        app.discovery_max_depth = max_depth;
        app.discovery_timeout_secs = timeout_secs;
        app.discovery_no_worktrees = no_worktrees;
        // Persist the active workspace's folder set (a no-op for an ad-hoc cwd/CLI-dirs session).
        app.save_state();
        let group_errors = app.init_groups(groups_config, &groups_cache);
        if let Some(error) = groups_config_error.or_else(|| group_errors.into_iter().next()) {
            app.show_toast(error);
        }
        app.icon_style
    };

    // Set up terminal and the single terminal reader (tuilith::input::EventStream + Follower).
    enable_raw_mode()?;
    let mut input = TerminalInput::open(reading)?;

    // Measure the terminal's own round-trip BEFORE the alternate screen and BEFORE starting the
    // follower so no follower query is in flight while waiting for the DSR reply.
    if perf_from_launch {
        let rtt = input.probe_rtt(Duration::from_millis(250));
        let mut app = app_state.lock().unwrap();
        app.perf.enable();
        app.perf.terminal_rtt = rtt;
    }

    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    input.enter()?;

    // Ensure terminal is restored on panic — including switching off mode-2031 colour-scheme
    // reports so the shell does not receive reports after a crash.
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let _ = io::stdout().write_all(tuilith::follow::DISABLE.as_bytes());
        let _ = io::stdout().write_all(b"\x1b[?1003l");
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            PopKeyboardEnhancementFlags,
            LeaveAlternateScreen,
            DisableMouseCapture
        );
        original_hook(panic_info);
    }));

    // The shared concurrency gate + throttle governor (drives back-off + recovery).
    let throttle = app_state.lock().unwrap().throttle.clone();
    tokio::spawn(worker::run_governor(throttle.clone()));

    // Stream repos in from the recursive walker: each batch is appended, its pulls + remote-url
    // discovery kick off immediately, and worktree discovery runs once the walk completes.
    tokio::spawn(run_discovery(
        Arc::clone(&app_state),
        roots.clone(),
        max_depth,
        throttle,
        max_jobs,
        timeout_secs,
        icon_style,
        no_worktrees,
        true,
    ));

    // Resolve dynamic (command/url) group memberships in the background; the task no-ops when
    // every dynamic group has a fresh cached membership.
    if app_state.lock().unwrap().any_dynamic_groups() {
        tokio::spawn(groups::run_group_resolution(Arc::clone(&app_state), false));
    }

    // Watch the binary on disk for a newer build (drives the reload notice).
    tokio::spawn(watch_for_new_build(Arc::clone(&app_state)));
    tokio::spawn(watch_for_releases(Arc::clone(&app_state)));

    let exit_code = run_event_loop(&mut terminal, &mut input, Arc::clone(&app_state)).await?;

    // Persist UI preferences (columns, info state, splitter) and caches, then wait synchronously
    // for the background persistence worker so nothing is lost on exit or reload.
    {
        let mut app = app_state.lock().unwrap();
        app.save_state();
        app.flush_cache(now_unix());
        app.flush_pr_cache();
    }
    persist::flush_sync();

    // Restore terminal: suspend pops keyboard flags and writes follow::DISABLE before leaving alt screen.
    input.suspend();
    drop(input);
    // Disable all-motion mouse tracking (hover effects) — DisableMouseCapture doesn't cover 1003.
    let _ = terminal.backend_mut().write_all(b"\x1b[?1003l");
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture)?;
    terminal.show_cursor()?;

    // Reload requested: replace this process with the new build, same argv. Never returns
    // on success (the fresh process sets up its own terminal and re-runs the pulls).
    if exit_code == RELOAD_EXIT {
        // After a rename-over install, /proc/self/exe reads "<path> (deleted)" — strip the
        // suffix so we exec the NEW file now living at the original path.
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("polygit"));
        let exe_str = exe.to_string_lossy();
        let exe = PathBuf::from(exe_str.strip_suffix(" (deleted)").unwrap_or(&exe_str));
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let error = reexec(&exe, &args);
        eprintln!("error: reload failed: {error}");
        return Ok(1);
    }

    // Same placement rule as the profile report below: after the alternate screen is gone, or the
    // report would be painted onto a buffer that is about to be discarded.
    {
        let app = app_state.lock().unwrap();
        if app.perf.enabled {
            eprintln!("{}", app.perf.report());
        }
    }

    // Emit the profile report only after the alternate screen is left so it
    // doesn't corrupt the display.
    if profiling {
        let rows = build_profile_rows(&app_state);
        let report = profile::format_report(rows);
        emit_report(&report, profile_out.as_deref())?;
    }

    Ok(exit_code)
}

/// Build profile rows from the shared repo state for the TUI run.
fn build_profile_rows(app_state: &Arc<Mutex<AppState>>) -> Vec<profile::ProfileRow> {
    let app = app_state.lock().unwrap();
    app.repos
        .iter()
        .map(|repo| {
            let state = repo.lock().unwrap();
            let status = match &state.status {
                RepoStatus::Updated => "updated",
                RepoStatus::UpToDate => "uptodate",
                RepoStatus::NoUpstream => "noupstream",
                RepoStatus::Skipped => "skipped",
                RepoStatus::Throttled => "throttled",
                RepoStatus::Failed => "failed",
                RepoStatus::Running { .. } => "running",
                RepoStatus::Queued => "queued",
            };
            let last_log_line = state
                .log
                .lines()
                .iter()
                .rev()
                .find(|line| !line.trim().is_empty())
                .cloned()
                .unwrap_or_default();
            profile::ProfileRow {
                name: state.name.clone(),
                branch: state.branch.clone().unwrap_or_else(|| "?".to_string()),
                status,
                elapsed: state.elapsed.unwrap_or_default(),
                last_log_line,
            }
        })
        .collect()
}

/// Write the profile report to the given file, or to stderr if none.
fn emit_report(report: &str, profile_out: Option<&std::path::Path>) -> Result<()> {
    match profile_out {
        Some(path) => std::fs::write(path, report)?,
        None => eprint!("{report}"),
    }
    Ok(())
}

/// Upper bound on how many superseded mouse-motion or drag reports one poll may drain before rendering.
/// Without a cap, a terminal producing motion faster than we render could keep the loop draining
/// forever and never draw — the highlight would stop moving entirely, which is worse than lag.
const MOTION_COALESCE_CAP: usize = 128;

/// Upper bound on how many queued burst input events (e.g. rapid key repeats or wheel ticks)
/// drain ahead of the next render so input never falls behind while preventing render starvation.
const EVENT_DRAIN_CAP: usize = 32;

/// Coalesce consecutive bare `Moved` or identical-button `Drag` events, returning the newest event
/// and how many superseded reports were dropped. Any non-coalesceable follow-up event is preserved
/// (pushed back onto `input` for `Drag`, or returned directly when a click supersedes bare `Moved`).
fn coalesce_mouse_event(
    mut event: Event,
    input: &mut TerminalInput,
    coalesce_motion: bool,
) -> Result<(Event, usize)> {
    let mut dropped = 0_usize;
    if !coalesce_motion {
        return Ok((event, 0));
    }
    while dropped < MOTION_COALESCE_CAP {
        let is_moved = matches!(event, Event::Mouse(MouseEvent { kind: MouseEventKind::Moved, .. }));
        let drag_btn = match event {
            Event::Mouse(MouseEvent { kind: MouseEventKind::Drag(btn), .. }) => Some(btn),
            _ => None,
        };
        if !is_moved && drag_btn.is_none() {
            break;
        }
        let Some(next) = input.next(Duration::ZERO)? else {
            break;
        };
        if is_moved {
            // Any newer event supersedes bare cursor motion; if `next` is a click/key/wheel,
            // replacing `event` ends the loop on the next check without losing `next`.
            event = next;
            dropped += 1;
        } else if let Some(btn) = drag_btn {
            if matches!(next, Event::Mouse(MouseEvent { kind: MouseEventKind::Drag(b), .. }) if b == btn)
            {
                event = next;
                dropped += 1;
            } else {
                // Keep the final drag coordinate AND deliver the follow-up (e.g. `Up`) next.
                input.push_front(next);
                break;
            }
        }
    }
    Ok((event, dropped))
}

/// Whether `event` is safe to dispatch in a pre-render burst without needing freshly-captured
/// click-region geometry (keys, wheel, resize, bare motion, drags). Mouse button Down/Up always
/// wait for a fresh render so hit-testing sees up-to-date layout rects.
fn is_burst_drainable(event: &Event) -> bool {
    match event {
        Event::Key(_) | Event::Resize(_, _) | Event::Paste(_) => true,
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::Moved
                | MouseEventKind::Drag(_)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
        ),
        _ => false,
    }
}

/// Whether a key event is a navigation keypress (recorded into `LightStage::Nav` as well as `Keyboard`).
fn is_nav_key(key: &KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Up
            | KeyCode::Down
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Char('j' | 'k' | 'h' | 'l' | 'g' | 'G')
    )
}

/// Lock-free RAII timer that records a stage duration into `LightTelemetry` on every loop exit
/// path (including early `continue;` arms inside the large event match).
struct StageTimer<'a>(&'a perf::LightTelemetry, perf::LightStage, Instant);
impl Drop for StageTimer<'_> {
    fn drop(&mut self) {
        self.0.record(self.1, self.2.elapsed());
    }
}

async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    input: &mut TerminalInput,
    app_state: Arc<Mutex<AppState>>,
) -> Result<i32> {
    let mut tick: u64 = 0;
    let light_telemetry = Arc::clone(&app_state.lock().unwrap().perf.light);
    let mut first_frame_drawn = false;
    let mut burst_events: usize = 0;
    let mut burst_allow_drain = false;

    // Track which repos to retry
    let mut retry_queue: Vec<usize> = Vec::new();

    // Whether the divider is currently being dragged with the mouse.
    let mut dragging_divider = false;
    let mut dragging_dock = false;
    let mut dragging_preview_split = false;
    let mut dragging_explorer_split = false;
    // Floating explorer window: `Some(grab_dx, grab_dy)` while dragging its title bar to move it
    // (offset from the window's top-left to the mouse, so the grab point stays put); resizing needs
    // no extra state since it just tracks the mouse directly.
    let mut dragging_explorer_window_move: Option<(i32, i32)> = None;
    let mut dragging_explorer_window_resize = false;
    // Tracks the list selection between frames: when it changes (keyboard / Alt+wheel nav, filter
    // preview, …) the view scrolls just enough to keep it visible. The plain wheel changes only
    // `list_scroll`, not the selection, so it never triggers this — the view scrolls freely.
    let mut last_list_selection: usize = usize::MAX;
    let mut last_branch_check = Instant::now();
    // Which scrollbar (if any) is currently being dragged.
    let mut scroll_drag: Option<app::ScrollKind> = None;

    // Set when `c` is pressed; the TUI is suspended to run claude code after event handling.
    let mut pending_claude: Option<std::path::PathBuf> = None;
    // Set when `l` is pressed; the TUI is suspended to run lazygit after event handling.
    let mut pending_lazygit: Option<std::path::PathBuf> = None;
    // Set by `p` / `P` (or their footer chips); consumed after event handling to open the PR viewer
    // (`pending_pr_view`) or the PR/compare page on GitHub (`pending_pr_web`). Repo index.
    let mut pending_pr_view: Option<usize> = None;
    let mut pending_pr_web: Option<usize> = None;
    // Set when the coverage panel opens (or refreshes); the loop spawns the async org scan.
    let mut pending_coverage = false;
    // Set when `c` is pressed in the coverage panel; the loop spawns the clone worker.
    let mut pending_coverage_clone = false;
    // Set by `Ctrl+L` (or the `^L repaint` footer chip); consumed at the top of the loop where
    // `terminal` is in scope, to force a full terminal repaint.
    let mut pending_repaint = false;

    // Last left-click (time, selection) for synthesizing double-click → open repo page.
    let mut last_click: Option<(Instant, usize)> = None;

    // Keys injected by clicking a footer hint — drained before polling real input, so a clicked
    // hint runs through the exact same key handler as a real keypress.
    let mut synthetic_keys: std::collections::VecDeque<KeyEvent> = std::collections::VecDeque::new();

    // Instrumentation, read once per iteration from `AppState` so the hot path branches on a local
    // rather than taking the lock. `coalesce_motion` is the A/B switch: `--no-coalesce` restores the
    // old one-frame-per-motion-report behaviour so the fix can be measured against it.
    let coalesce_motion = !std::env::var("POLYGIT_NO_COALESCE").is_ok_and(|v| v == "1");
    // One event is dispatched per iteration; this carries it to the render block at the top of the
    // NEXT one, which already holds the `AppState` lock. Recording it at the dispatch instead would
    // mean taking the lock again on the hot path just to bump a counter.
    let mut pending_event: Option<(Instant, usize)> = None;
    // `Some(grab_dx, grab_dy)` while the perf panel's title bar is being dragged — the offset from
    // its origin to the cursor, so the grab point stays put.
    let mut dragging_perf_panel: Option<(i32, i32)> = None;

    // Whether all-motion mouse tracking (DEC 1003) is currently enabled in the terminal; kept in
    // sync with the `hover_effects` setting each render.
    let mut hover_tracking_on = false;
    // Dwell tracking for the footer-command tooltip: which command the cursor is resting on and
    // since when. The tooltip appears once it's been the same command for ~1s.
    let mut hover_dwell_text: Option<String> = None;
    let mut hover_dwell_since = Instant::now();

    loop {
        let iter_started = Instant::now();

        // Priority input burst drain: if we just handled a burst-safe event (nav key, typing,
        // wheel, motion, drag) and another burst-safe event is ALREADY queued in the tty buffer,
        // dispatch it immediately BEFORE doing housekeeping ticks or a redundant intermediate
        // `terminal.draw`. Mouse clicks (Down/Up) wait for a fresh render so hit-testing always
        // sees up-to-date geometry. Capped at `EVENT_DRAIN_CAP` so rendering can never starve.
        let mut coalesced_motion = 0_usize;
        let next_event = if first_frame_drawn
            && burst_allow_drain
            && burst_events < EVENT_DRAIN_CAP
            && pending_claude.is_none()
            && pending_lazygit.is_none()
            && !pending_repaint
            && pending_pr_view.is_none()
            && pending_pr_web.is_none()
            && !pending_coverage
            && !pending_coverage_clone
            && retry_queue.is_empty()
            && synthetic_keys.is_empty()
        {
            if let Some(ev) = input.next(Duration::ZERO)? {
                if is_burst_drainable(&ev) {
                    let (ev, dropped) = coalesce_mouse_event(ev, input, coalesce_motion)?;
                    coalesced_motion = dropped;
                    Some(ev)
                } else {
                    input.push_front(ev);
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let next_event = if next_event.is_some() {
            next_event
        } else {
        // Suspend the TUI and run claude code when requested (set by a key/click last iteration).
        if let Some(path) = pending_claude.take() {
            let (agent, skip) = {
                let app = app_state.lock().unwrap();
                (app.claude_agent, app.claude_skip_permissions)
            };
            launch_claude(terminal, input, &path, agent, skip)?;
        }

        // Force a full terminal repaint (`Ctrl+L` / the `^L repaint` footer chip): clears stale or
        // garbled glyphs some terminal emulators can leave behind, and resets ratatui's diff buffer
        // so the next unconditional `terminal.draw()` below rewrites every cell — mirrors
        // `launch_claude`/`launch_lazygit`'s own post-suspend `terminal.clear()`.
        if pending_repaint {
            pending_repaint = false;
            terminal.clear()?;
            app_state.lock().unwrap().show_toast("screen repainted");
        }

        // Open the PR viewer for the selected repo's detected PR (loads via `gh pr view`), or toast
        // when none is detected. Shared by the `p` key and the `p pr` footer chip.
        if let Some(idx) = pending_pr_view.take() {
            let mut app = app_state.lock().unwrap();
            if app.open_pr_modal_for_repo(idx) {
                drop(app);
                tokio::spawn(run_pr_view(Arc::clone(&app_state)));
            } else {
                app.show_toast("No open PR detected for this repo");
            }
        }
        // Kick off the org-coverage scan for the just-opened (or refreshed) coverage panel.
        if std::mem::take(&mut pending_coverage) {
            tokio::spawn(run_coverage_scan(Arc::clone(&app_state)));
        }
        // Clone the coverage panel's checked-missing repos.
        if std::mem::take(&mut pending_coverage_clone) {
            tokio::spawn(run_coverage_clone(Arc::clone(&app_state)));
        }
        // Open the PR on GitHub (existing PR, else compare-vs-base). Base resolves off-thread.
        if let Some(idx) = pending_pr_web.take() {
            tokio::spawn(run_open_pr_web(Arc::clone(&app_state), idx));
        }

        // Suspend the TUI and run lazygit when requested, or note that it isn't installed.
        if let Some(path) = pending_lazygit.take() {
            if lazygit_available() {
                launch_lazygit(terminal, input, &path)?;
            } else {
                let mut app = app_state.lock().unwrap();
                if app.repo_page.is_some() {
                    app.repo_page_message = Some("lazygit not found on PATH".to_string());
                } else if let Some(idx) = app.selected_repo_index() {
                    app.repos[idx]
                        .lock()
                        .unwrap()
                        .log
                        .push("lazygit not found on PATH".to_string());
                }
            }
        }

        // A pinned version finished installing over the running binary — re-exec into it (the
        // reload path strips the post-rename `(deleted)` suffix, like the Ctrl-R reload).
        if app_state.lock().unwrap().pin_auto_reload {
            return Ok(RELOAD_EXIT);
        }

        // Ask the terminal (or desktop fallback) for its light/dark when due; replies arrive
        // through `input.next` and update `auto_dark` / `auto_source` below.
        input.tick();

        // Update the "all done" edge. Selection is never moved automatically — it stays wherever
        // the user put it (no follow-the-running-repo, no jump-to-Result-when-complete).
        {
            let mut app = app_state.lock().unwrap();
            app.auto_dark = input.dark();
            app.auto_source = input.reading().source;
            // Short-circuit once settled: when `app.all_done` is already true, skip the O(N)
            // per-repo mutex scan completely (re-armed whenever a retry/refetch batch starts).
            if !app.all_done && app.discovery_done && !app.repos.is_empty() {
                let suppressed = app.auto_pull_suppressed;
                let all_done = app.repos.iter().all(|repo| {
                    let status = &repo.lock().unwrap().status;
                    if suppressed {
                        !status.is_running()
                    } else {
                        status.is_terminal()
                    }
                });

                if all_done {
                    app.all_done = true;
                    app.finished_elapsed = Some(app.start.elapsed());
                    // Persist each repo's fresh terminal status asynchronously off the UI thread.
                    app.flush_cache(now_unix());
                    app.flush_pr_cache();
                }
            }
        }

        // Pull throttled repos whose backoff has elapsed back into the retry queue.
        {
            let app = app_state.lock().unwrap();
            let due = app.throttle.take_due_retries();
            drop(app);
            retry_queue.extend(due);
        }

        // Process retry queue
        if !retry_queue.is_empty() {
            let (control, max_jobs, icon_style, timeout_secs) = {
                let app = app_state.lock().unwrap();
                (app.throttle.clone(), app.max_jobs, app.icon_style, app.discovery_timeout_secs)
            };

            // A fresh batch of work is starting: restart the header timer and re-arm the
            // all-done edge so it freezes again once this batch completes.
            {
                let mut app = app_state.lock().unwrap();
                app.start = Instant::now();
                app.finished_elapsed = None;
                app.all_done = false;
            }

            // Capture each repo's REAL prior status before re-queueing it — run_refetch_batch flashes
            // a status change against this, not against the transient `Queued` we set below (which
            // made every no-op refetch flash). Collected in lockstep with repos_to_retry.
            let mut old_status: Vec<RepoStatus> = Vec::new();
            let repos_to_retry: Vec<SharedRepoState> = retry_queue
                .drain(..)
                .map(|idx| {
                    let app = app_state.lock().unwrap();
                    let repo = Arc::clone(&app.repos[idx]);
                    {
                        let mut state = repo.lock().unwrap();
                        old_status.push(state.status.clone());
                        state.status = RepoStatus::Queued;
                        state.log.clear();
                        state.auto_scroll = true;
                        // Keep the cached details visible during the refresh; run_refetch_batch
                        // diffs old vs new and flashes only the cells that actually changed.
                    }
                    repo
                })
                .collect();

            let app_state_clone = Arc::clone(&app_state);
            tokio::spawn(async move {
                run_refetch_batch(
                    app_state_clone,
                    repos_to_retry,
                    old_status,
                    control,
                    max_jobs,
                    timeout_secs,
                    icon_style,
                )
                .await;
            });
        }

        // Drain queued "switch to base & pull" requests (from the `S` key / kebab / info / result
        // chip): switch each repo to the chosen base and pull it via a background worker (like
        // refetch — no screen suspend). The repo's log is cleared first so the output reads cleanly.
        let switch_requests: Vec<(usize, String)> =
            std::mem::take(&mut app_state.lock().unwrap().pending_switch);
        for (idx, base) in switch_requests {
            let (control, icon_style, timeout_secs) = {
                let app = app_state.lock().unwrap();
                {
                    let mut state = app.repos[idx].lock().unwrap();
                    state.log.clear();
                    state.auto_scroll = true;
                }
                (app.throttle.clone(), app.icon_style, app.discovery_timeout_secs)
            };
            tokio::spawn(run_switch_and_pull(
                Arc::clone(&app_state),
                idx,
                base,
                control,
                timeout_secs,
                icon_style,
            ));
        }

        // Render
        {
            // Time the lock acquisition itself: the render holds `AppState` while a dozen worker
            // tasks want it too, so contention here shows up as hover lag with no slow frame to
            // blame it on — exactly the case the other channels cannot explain.
            let lock_started = Instant::now();
            let mut app = app_state.lock().unwrap();
            if app.perf.enabled {
                app.perf.lock_wait.record(lock_started.elapsed());
                if let Some((at, queued)) = pending_event.take() {
                    app.perf.event_read(at, queued);
                }
            }
            // Cleared unconditionally: a session with perf off must not accumulate a stale event.
            pending_event = None;
            // Keep the selection in view whenever it moved this frame (keyboard / Alt+wheel nav,
            // filter preview, reselect after a layout change). A plain wheel scroll leaves the
            // selection unchanged, so this is skipped and the view stays where the wheel left it.
            if app.selected != last_list_selection {
                let viewport = app.list_rows_area.height as usize;
                app.ensure_list_selection_visible(viewport);
                last_list_selection = app.selected;
            }
            // Sync all-motion mouse tracking (DEC 1003) to the hover-effects setting: on enables
            // `Moved` events for hover highlighting; off restores the terminal's own selection.
            if app.hover_effects != hover_tracking_on {
                let mut out = io::stdout();
                // Off must re-assert button/SGR tracking: some terminals drop click reporting
                // entirely when all-motion (1003) is turned off, leaving the UI unclickable.
                let seq: &[u8] = if app.hover_effects {
                    b"\x1b[?1003h"
                } else {
                    b"\x1b[?1003l\x1b[?1000h\x1b[?1002h\x1b[?1006h"
                };
                let _ = out.write_all(seq);
                let _ = out.flush();
                hover_tracking_on = app.hover_effects;
                if !app.hover_effects {
                    app.hover = None;
                }
            }
            // Hover affordances (reads last frame's click regions — the layout is stable
            // frame-to-frame): a help-link URL shown bottom-left immediately (browser-style), and a
            // dwell tooltip after 1s over either a help link (its URL) or a footer command.
            let help_url = if app.show_help && app.help_tab == app::HelpTab::About {
                app.hover.and_then(|(_, row)| {
                    app.help_links.iter().find(|(link_row, _)| *link_row == row).map(|(_, url)| url.clone())
                })
            } else {
                None
            };
            app.status_hint = help_url.clone();
            // Hovering a built-command token (CLI builder tab) dwells a "click to remove" tip.
            let cli_cmd_tip = if app.show_help && app.help_tab == app::HelpTab::CliFlags {
                app.hover.and_then(|(_, row)| {
                    app.cli_command_click
                        .iter()
                        .any(|(token_row, _)| *token_row == row)
                        .then(|| "click to remove this flag from the command".to_string())
                })
            } else {
                None
            };
            let settings_tip = if app.show_settings {
                app.hover.and_then(|(col, row)| {
                    app.settings_hit_at(col, row).and_then(|(setting_row, option)| {
                        let tip = AppState::settings_tip(setting_row, option)?;
                        // The Theme row says what `auto` currently resolves to and which signal
                        // decided it, so a fallback guess is never mistaken for an observation.
                        if option.is_none() && setting_row == crate::app::settings_row("Theme") {
                            let mode = if app.auto_dark { "dark" } else { "light" };
                            return Some(format!(
                                "{tip} · auto is showing {mode} (from {})",
                                app.auto_source.label()
                            ));
                        }
                        Some(tip.to_string())
                    })
                })
            } else {
                None
            };
            // Cursor-anchored tips (settings rows, help links, footer commands) sit above the
            // cursor; column-header / count-tail tips carry their own anchor + side (below the
            // header). The floating engine flips/shifts each to stay on-screen.
            let cursor = app.hover;
            // Keep the active tooltip alive while the cursor is over its own popup OR its anchor
            // (the header it dropped from) — so moving from the header down into the popup never
            // crosses a dead gap (e.g. the column-header underline row) that would dismiss it before
            // you can reach the `[x]` hide button.
            let over_popup = app.hover_tooltip.as_ref().is_some_and(|tip| {
                cursor.is_some_and(|(col, row)| {
                    point_in(app.tooltip_rect, col, row) || point_in(tip.anchor, col, row)
                })
            });
            if !over_popup {
                // Per-area tooltip gating: the master switch plus each area's own toggle (the
                // Tooltips settings group). `cursor_tip` still requires `hover_effects` upstream.
                let tips = app.tooltips;
                let dwell: Option<app::HoverTip> = settings_tip
                    .filter(|_| tips.settings)
                    .and_then(|tip| cursor_tip(cursor, tip))
                    .or_else(|| {
                        help_url.filter(|_| tips.links).and_then(|url| cursor_tip(cursor, url))
                    })
                    .or_else(|| {
                        cli_cmd_tip.filter(|_| tips.settings).and_then(|tip| cursor_tip(cursor, tip))
                    })
                    .or_else(|| {
                        // PR-modal "created" timeago: dwell shows the absolute date/time.
                        if app.pr_modal.is_none() || tips.all_off() {
                            return None;
                        }
                        cursor
                            .and_then(|(col, row)| {
                                app.pr_created_region.as_ref().and_then(|(tip_row, start, end, abs)| {
                                    (*tip_row == row && col >= *start && col < *end).then(|| abs.clone())
                                })
                            })
                            .and_then(|abs| cursor_tip(cursor, abs))
                    })
                    .or_else(|| {
                        // A truncated Hotkeys row (…): hover shows the full action text.
                        if !(app.show_help && app.help_tab == app::HelpTab::Hotkeys && tips.links) {
                            return None;
                        }
                        cursor
                            .and_then(|(col, row)| {
                                app.help_trunc_tips
                                    .iter()
                                    .find(|(tip_row, start, end, _)| {
                                        *tip_row == row && col >= *start && col < *end
                                    })
                                    .map(|(_, _, _, full)| full.clone())
                            })
                            .and_then(|full| cursor_tip(cursor, full))
                    })
                    .or_else(|| {
                        cursor.and_then(|(col, row)| app.tooltip_at(col, row)).and_then(
                            |(text, anchor, placement, hide_column, area)| {
                                let allowed = match area {
                                    app::TooltipArea::Header => tips.headers,
                                    app::TooltipArea::Count => tips.counts,
                                    app::TooltipArea::Info => !tips.all_off(),
                                    // No switch of its own: the panel is already opt-in behind
                                    // Ctrl+T, so a second toggle would gate a thing you had to ask
                                    // for twice. The master switch still applies.
                                    app::TooltipArea::Perf => !tips.all_off(),
                                };
                                allowed.then_some(app::HoverTip {
                                    text,
                                    anchor,
                                    placement,
                                    // The perf panel draws after the tooltip, so a popover that
                                    // flipped back across it would be painted over.
                                    flip: area != app::TooltipArea::Perf,
                                    hide_column,
                                })
                            },
                        )
                    })
                    .or_else(|| {
                        if !tips.footer {
                            return None;
                        }
                        cursor
                            .and_then(|(col, row)| app.command_at(col, row))
                            .and_then(|cmd| cursor_tip(cursor, app.command_tooltip(cmd)))
                    });
                let dwell_text = dwell.as_ref().map(|tip| tip.text.clone());
                if dwell_text != hover_dwell_text {
                    hover_dwell_text = dwell_text;
                    hover_dwell_since = Instant::now();
                    app.hover_tooltip = None;
                } else if let Some(tip) = dwell {
                    if app.hover_tooltip.is_none()
                        && hover_dwell_since.elapsed() >= Duration::from_millis(1000)
                    {
                        app.hover_tooltip = Some(tip);
                    }
                }
            }
            // Periodic local branch/status refresh (no pull) when enabled — check the timer
            // BEFORE scanning repos (`any_pull_running`), so idle ticks do zero repo locking.
            if app.branch_check == app::BranchCheck::Auto && app.discovery_done {
                let interval =
                    Duration::from_secs(AppState::branch_check_interval_secs(app.repos.len()));
                if last_branch_check.elapsed() >= interval && !app.any_pull_running() {
                    last_branch_check = Instant::now();
                    tokio::spawn(run_all_details(app.repos.clone(), app.max_jobs, true));
                }
            }
            app.divider_dragging = dragging_divider;
            app.scrollbar_dragging = scroll_drag;
            // Latch the pulled/chg columns on once a delta lands, so a retry doesn't flicker them.
            app.refresh_pulled_seen();
            // Master-detail: while the restored panel [4] is open and the list ([1]) has focus, keep
            // the panel pointed at the selected repo (cheap no-op when it's already on that repo).
            maybe_follow_repo_page(&mut app);

            // `terminal.draw` = our render closure, then ratatui's buffer diff and the escape-
            // sequence write to the tty. Timing the closure separately is what separates "our
            // layout is slow" from "this terminal is slow to accept output" — the render channels
            // are recorded inside `render::render`, so `flush` here is the remainder.
            let perf_on = app.perf.enabled;
            let draw_started = Instant::now();
            terminal.draw(|frame| render::render(frame, &mut app, tick))?;
            let whole = draw_started.elapsed();
            let iter = iter_started.elapsed();
            light_telemetry.record(perf::LightStage::Tick, iter.saturating_sub(whole));
            if perf_on {
                let self_started = Instant::now();
                // `render::render` recorded THIS frame's build and overlay times. The overlay is
                // drawn inside the same `draw` call, so billing it to the remainder would charge
                // the panel's own cost to the emulator — the one channel the verdict reads to
                // blame the emulator.
                let (frame_took, flush_took) =
                    perf::attribute_frame(whole, app.perf.last_build, app.perf.last_overlay);
                app.perf.frame.record(frame_took);
                app.perf.flush.record(flush_took);
                app.perf.observe_frame(Instant::now(), frame_took, flush_took);
                app.perf.frame_done(Instant::now());
                app.perf.upkeep.record(iter.saturating_sub(whole));
                app.perf.iter.record(iter);
                app.perf.record_self_overhead(self_started.elapsed());
            }
        }
        first_frame_drawn = true;
        burst_events = 0;

        // Handle events with a short timeout for animation. A clicked footer hint queues a
        // synthetic key, drained here before polling real input so it dispatches identically.
        let poll_timeout = Duration::from_millis(50);
        if let Some(key) = synthetic_keys.pop_front() {
            Some(Event::Key(key))
        } else if let Some(event) = input.next(poll_timeout)? {
            let (event, dropped) = coalesce_mouse_event(event, input, coalesce_motion)?;
            coalesced_motion = dropped;
            Some(event)
        } else {
            None
        }
        };
        if let Some(next_event) = next_event {
            // Every event counts, whatever its kind — key, click, wheel, drag, resize, paste.
            // Gated behind the motion branch (where this used to live) it counted exactly the same
            // stream as `motion_read`, so `event/s` and `motion/s` were always the same number and
            // `backlog` described only coalescing. Drained by the next render.
            pending_event = Some((Instant::now(), coalesced_motion));
            burst_events += 1;
            burst_allow_drain = is_burst_drainable(&next_event);
            let _stage_timer = match &next_event {
                Event::Key(_) => Some(StageTimer(&light_telemetry, perf::LightStage::Keyboard, Instant::now())),
                Event::Mouse(_) => Some(StageTimer(&light_telemetry, perf::LightStage::Mouse, Instant::now())),
                _ => None,
            };
            let _nav_timer = match &next_event {
                Event::Key(key) if is_nav_key(key) => {
                    Some(StageTimer(&light_telemetry, perf::LightStage::Nav, Instant::now()))
                }
                Event::Mouse(mouse)
                    if matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) =>
                {
                    Some(StageTimer(&light_telemetry, perf::LightStage::Nav, Instant::now()))
                }
                _ => None,
            };
            match next_event {
            Event::Mouse(mouse) => {
                let mut app = app_state.lock().unwrap();

                // Record the cursor for the hover highlight — only when the feature is on, so a
                // stray motion event (e.g. just after toggling off) can't resurrect a highlight.
                if app.hover_effects {
                    app.hover = Some((mouse.column, mouse.row));
                }
                // Bare cursor motion carries no action beyond the hover position recorded above.
                if matches!(mouse.kind, MouseEventKind::Moved) {
                    if app.perf.enabled {
                        app.perf.motion_read(Instant::now());
                    }
                    continue;
                }

                // The perf overlay floats above every pane and modal, so its `[x]` is hit-tested
                // before anything underneath it can claim the click.
                if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                    && region_hit(app.perf_close_click, mouse.column, mouse.row)
                {
                    app.perf.toggle_overlay();
                    app.show_toast("perf overlay off");
                    continue;
                }
                // The panel's menu chip, then its title-bar drag. Both sit above the
                // swallow-everything rule below, which would otherwise absorb them.
                if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                    && region_hit(app.perf_menu_click, mouse.column, mouse.row)
                {
                    app.open_perf_menu();
                    continue;
                }
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left)
                        if point_in(app.perf_drag_area, mouse.column, mouse.row) =>
                    {
                        // Offset from the panel's origin to the cursor, so the grab point stays
                        // under the pointer instead of the panel jumping to it.
                        dragging_perf_panel = Some((
                            i32::from(app.perf_panel_rect.x) - i32::from(mouse.column),
                            i32::from(app.perf_panel_rect.y) - i32::from(mouse.row),
                        ));
                        continue;
                    }
                    MouseEventKind::Drag(MouseButton::Left) if dragging_perf_panel.is_some() => {
                        if let Some((grab_dx, grab_dy)) = dragging_perf_panel {
                            let bounds = app.frame_area;
                            let size =
                                (app.perf_panel_rect.width, app.perf_panel_rect.height);
                            let mut window = tuilith::float::Window::new(
                                app.perf.placement.placement(),
                                size,
                                (1, 1),
                            );
                            window.move_to(
                                i32::from(mouse.column) + grab_dx,
                                i32::from(mouse.row) + grab_dy,
                                bounds,
                            );
                            app.perf.placement.set_placement(window.placement());
                            // Dragging the panel emits Drag reports, which are not coalesced — so
                            // it inflates the numbers it is plotting. Mark the second rather than
                            // hide it: the reading is real, it just is not about the app.
                            app.perf.series.mark_perturbed(Instant::now());
                        }
                        continue;
                    }
                    MouseEventKind::Up(MouseButton::Left) if dragging_perf_panel.is_some() => {
                        dragging_perf_panel = None;
                        app.save_state();
                        continue;
                    }
                    _ => {}
                }

                // Everything else inside the panel belongs to the panel. Without this a click in
                // the middle of it selects the repo row behind it, a wheel scrolls that list, and a
                // drag near its left edge grabs the splitter underneath — the panel is opaque on
                // screen, so it has to be opaque to the mouse too.
                if !app.perf_panel_rect.is_empty()
                    && point_in(app.perf_panel_rect, mouse.column, mouse.row)
                {
                    continue;
                }

                // The dwell tooltip's `[x]` hides that column. The popup floats above every pane, so
                // it's hit-tested first — before the splitter/scrollbar grabs underneath it.
                if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                    if let Some((_, _, _, column)) = app.tooltip_hide_click.filter(|&(r, s, e, _)| {
                        mouse.row == r && mouse.column >= s && mouse.column < e
                    }) {
                        app.toggle_column(column);
                        app.save_state();
                        app.hover_tooltip = None;
                        app.tooltip_hide_click = None;
                        continue;
                    }
                }

                // Layout-splitter grabs (dock boundary + info/result split) are suppressed while any
                // overlay is up, so a click on the modal (or the splitter row beneath it) is absorbed
                // by the modal instead of leaking through to start a resize drag.
                let overlay_open = app.any_modal_open()
                    || app.dropdown.is_some()
                    || app.picker.is_some()
                    || app.finder.is_some();

                // Dragging the restored panel's top boundary resizes it (a horizontal splitter).
                // Handled before the repo-page/modal dispatch so a grab on the boundary wins — but
                // the title-bar buttons live on that same border row, so exclude their columns or
                // the maximize/restore and `[esc back]` buttons could never be clicked.
                let on_dock_boundary = !overlay_open
                    && app
                        .dock_divider_row
                        .is_some_and(|row| mouse.row == row || mouse.row + 1 == row)
                    && !app.title_button_hit(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) if on_dock_boundary => {
                        dragging_dock = true;
                        app.set_dock_from_row(mouse.row);
                        continue;
                    }
                    MouseEventKind::Drag(MouseButton::Left) if dragging_dock => {
                        app.set_dock_from_row(mouse.row);
                        continue;
                    }
                    MouseEventKind::Up(MouseButton::Left) if dragging_dock => {
                        dragging_dock = false;
                        app.save_state();
                        continue;
                    }
                    _ => {}
                }

                // Dragging the info/result boundary inside the preview resizes the two panels (a
                // horizontal splitter within the right pane). Only over the preview pane's columns.
                let on_preview_split = !overlay_open
                    && app.preview_divider_row.is_some_and(|row| {
                        (mouse.row == row || mouse.row + 1 == row) && mouse.column >= app.divider_col
                    })
                    // The result/info pane's top-border buttons (copy `📋`, maximize `m▢`) sit on
                    // this row — exclude them so a click on a button isn't stolen by the splitter grab.
                    && !app.title_button_hit(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) if on_preview_split => {
                        dragging_preview_split = true;
                        app.set_preview_split_from_row(mouse.row);
                        continue;
                    }
                    MouseEventKind::Drag(MouseButton::Left) if dragging_preview_split => {
                        app.set_preview_split_from_row(mouse.row);
                        continue;
                    }
                    MouseEventKind::Up(MouseButton::Left) if dragging_preview_split => {
                        dragging_preview_split = false;
                        app.save_state();
                        continue;
                    }
                    _ => {}
                }

                // The floating explorer window's pin button, resize grip, and title-bar drag are
                // handled here — before the generic scrollbar grab below — so they always win even
                // when the resize-grip corner happens to overlap a scrollbar hit-region left over
                // from a previous frame.
                let floating_explorer = app.explorer.as_ref().filter(|explorer| explorer.mode == explorer::SurfaceMode::Floating);
                let explorer_pin_click = floating_explorer.and_then(|explorer| explorer.pin_click);
                let explorer_resize_click = floating_explorer.and_then(|explorer| explorer.resize_click);
                let explorer_titlebar_area = floating_explorer.map(|explorer| explorer.titlebar_drag_area);
                let on_explorer_resize = explorer_resize_click.is_some_and(|(row, col)| mouse.row == row && mouse.column == col);
                let on_explorer_titlebar = explorer_titlebar_area.is_some_and(|rect| point_in(rect, mouse.column, mouse.row));
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) if region_hit(explorer_pin_click, mouse.column, mouse.row) => {
                        app.toggle_explorer_pin();
                        continue;
                    }
                    MouseEventKind::Down(MouseButton::Left) if on_explorer_resize => {
                        dragging_explorer_window_resize = true;
                        continue;
                    }
                    MouseEventKind::Drag(MouseButton::Left) if dragging_explorer_window_resize => {
                        let bounds = app.dock_full_area;
                        if let Some(explorer) = app.explorer.as_mut() { explorer.resize_floating_to(mouse.column, mouse.row, bounds); }
                        continue;
                    }
                    MouseEventKind::Up(MouseButton::Left) if dragging_explorer_window_resize => {
                        dragging_explorer_window_resize = false;
                        app.store_explorer_geometry();
                        app.save_state();
                        continue;
                    }
                    MouseEventKind::Down(MouseButton::Left) if on_explorer_titlebar => {
                        if let Some(explorer) = app.explorer.as_ref() {
                            dragging_explorer_window_move = Some((
                                explorer.area.x as i32 - mouse.column as i32,
                                explorer.area.y as i32 - mouse.row as i32,
                            ));
                        }
                        continue;
                    }
                    MouseEventKind::Drag(MouseButton::Left) if dragging_explorer_window_move.is_some() => {
                        if let Some((grab_dx, grab_dy)) = dragging_explorer_window_move {
                            let bounds = app.dock_full_area;
                            if let Some(explorer) = app.explorer.as_mut() {
                                explorer.move_floating_to(mouse.column as i32 + grab_dx, mouse.row as i32 + grab_dy, bounds);
                            }
                        }
                        continue;
                    }
                    MouseEventKind::Up(MouseButton::Left) if dragging_explorer_window_move.is_some() => {
                        dragging_explorer_window_move = None;
                        app.store_explorer_geometry();
                        app.save_state();
                        continue;
                    }
                    _ => {}
                }

                // Draggable scrollbars (preview, diff panels, help, repo page) are handled here,
                // before the per-view gates, so a grab works in any modal/view.
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(kind) = app.scrollbar_at(mouse.column, mouse.row) {
                            scroll_drag = Some(kind);
                            if let Some(value) = app.scroll_value_for(kind, mouse.column, mouse.row) {
                                if app.apply_scroll(kind, value) {
                                    drop(app);
                                    tokio::spawn(run_diff_modal_file(Arc::clone(&app_state)));
                                }
                            }
                            continue;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if let Some(kind) = scroll_drag {
                            if let Some(value) = app.scroll_value_for(kind, mouse.column, mouse.row) {
                                if app.apply_scroll(kind, value) {
                                    drop(app);
                                    tokio::spawn(run_diff_modal_file(Arc::clone(&app_state)));
                                }
                            }
                            continue;
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if scroll_drag.take().is_some() {
                            continue;
                        }
                    }
                    _ => {}
                }

                // Pane maximize/restore buttons (the `m▢`/`m▣` on the List/Info/Result top borders) —
                // gated so an open modal/dropdown/finder/picker makes panes behind it inert.
                if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                    if !app.any_modal_open()
                        && app.dropdown.is_none()
                        && app.picker.is_none()
                        && app.finder.is_none()
                    {
                        if let Some(&(.., pane)) =
                            app.max_click.iter().find(|&&(row, start, end, _)| {
                                mouse.row == row && mouse.column >= start && mouse.column < end
                            })
                        {
                            app.toggle_maximized(pane);
                            continue;
                        }
                    }
                }

                // Folder picker: footer hints inject keys; [x]/outside cancel; a breadcrumb navigates;
                // a row click activates it (folder → open, repo → select); wheel scrolls rows.
                if app.picker.is_some() {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => {
                            let step = wheel_step(
                                mouse.modifiers,
                                1,
                                app.picker_area.height.saturating_sub(5) as usize,
                            );
                            app.picker.as_mut().unwrap().move_by(-(step as isize));
                            continue;
                        }
                        MouseEventKind::ScrollDown => {
                            let step = wheel_step(
                                mouse.modifiers,
                                1,
                                app.picker_area.height.saturating_sub(5) as usize,
                            );
                            app.picker.as_mut().unwrap().move_by(step as isize);
                            continue;
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            if let Some(hint) = app.hint_at(mouse.column, mouse.row) {
                                synthetic_keys.push_back(hint_key_event(hint));
                                continue;
                            }
                            if region_hit(app.picker_close_click, mouse.column, mouse.row) {
                                app.sync_picker_bookmarks();
                                app.picker = None;
                                continue;
                            }
                            if let Some(target) = app
                                .picker_crumbs_click
                                .iter()
                                .find(|(row, start, end, _)| {
                                    mouse.row == *row && mouse.column >= *start && mouse.column < *end
                                })
                                .map(|(.., path)| path.clone())
                            {
                                app.picker.as_mut().unwrap().go(target);
                                continue;
                            }
                            if let Some(&(_, view_index)) =
                                app.picker_rows_click.iter().find(|(row, _)| *row == mouse.row)
                            {
                                let picker = app.picker.as_mut().unwrap();
                                picker.select(view_index);
                                if let tuilith::find::browse::Outcome::Picked(path) = picker.activate()
                                {
                                    app.sync_picker_bookmarks();
                                    app.picker = None;
                                    if let Some(abs) = app.add_root(path) {
                                        let throttle = app.throttle.clone();
                                        let max_jobs = app.max_jobs;
                                        let depth = app.discovery_max_depth;
                                        let timeout = app.discovery_timeout_secs;
                                        let icons = app.icon_style;
                                        let no_wt = app.discovery_no_worktrees;
                                        drop(app);
                                        tokio::spawn(run_discovery(
                                            Arc::clone(&app_state),
                                            vec![abs],
                                            depth,
                                            throttle,
                                            max_jobs,
                                            timeout,
                                            icons,
                                            no_wt,
                                            false,
                                        ));
                                    }
                                }
                                continue;
                            }
                            if !point_in(app.picker_area, mouse.column, mouse.row) {
                                app.sync_picker_bookmarks();
                                app.picker = None;
                                continue;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Finder overlay: footer hints inject their key; [x]/outside close it; a row
                // click selects + jumps; wheel scrolls matches. Other mouse events swallowed.
                if app.finder.is_some() {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => {
                            let step = wheel_step(
                                mouse.modifiers,
                                1,
                                app.finder_area.height.saturating_sub(5) as usize,
                            );
                            app.finder.as_mut().unwrap().move_by(-(step as isize));
                            continue;
                        }
                        MouseEventKind::ScrollDown => {
                            let step = wheel_step(
                                mouse.modifiers,
                                1,
                                app.finder_area.height.saturating_sub(5) as usize,
                            );
                            app.finder.as_mut().unwrap().move_by(step as isize);
                            continue;
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            if let Some(hint) = app.hint_at(mouse.column, mouse.row) {
                                synthetic_keys.push_back(hint_key_event(hint));
                                continue;
                            }
                            if region_hit(app.finder_close_click, mouse.column, mouse.row) {
                                app.finder = None;
                                continue;
                            }
                            if let Some(&(_, view_index)) =
                                app.finder_rows_click.iter().find(|(row, _)| *row == mouse.row)
                            {
                                let finder = app.finder.as_mut().unwrap();
                                finder.select(view_index);
                                let selected = finder.pick().map(|item| item.key());
                                if let Some(key) = selected {
                                    app.finder = None;
                                    app.finder_jump(&key);
                                }
                                continue;
                            }
                            if !point_in(app.finder_area, mouse.column, mouse.row) {
                                app.finder = None;
                                continue;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // A clicked footer hint injects its key — works over the repo page and every modal
                // footer, since only the visible footer's regions are registered this frame.
                if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                    if let Some(hint) = app.hint_at(mouse.column, mouse.row) {
                        // A click on the restored panel's footer acts on panel [4]: focus it first so
                        // the injected key reaches the repo-page handler (not the list).
                        if app.repo_page.is_some()
                            && app.maximized.is_none()
                            && point_in(app.dock_rect, mouse.column, mouse.row)
                        {
                            app.focus = Pane::RepoPage;
                        }
                        synthetic_keys.push_back(hint_key_event(hint));
                        continue;
                    }
                }

                // Update notice buttons work over any view (the notice renders above panes).
                if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                    let pending = app.undismissed_release().map(|(version, _)| version.to_string());
                    if region_hit(app.update_close_click, mouse.column, mouse.row) {
                        // Dismiss whichever notice is showing — the staged build takes precedence
                        // in the renderer, so match that order here.
                        match pending {
                            Some(version) if !app.update_available || app.update_dismissed => {
                                app.release_dismissed = Some(version)
                            }
                            _ => app.update_dismissed = true,
                        }
                        continue;
                    }
                    if region_hit(app.update_reload_click, mouse.column, mouse.row) {
                        if app.update_available && !app.update_dismissed {
                            drop(app);
                            return Ok(RELOAD_EXIT);
                        }
                        if let Some(version) = pending.filter(|_| app.pin_status.is_none()) {
                            drop(app);
                            spawn_confirm_action(&app_state, ConfirmAction::PinVersion { version });
                        }
                        continue;
                    }
                }

                // Footer status-bar commands are clickable in every context — including over an
                // open modal, where only settings/help/repaint/quit stay live (the rest are inert
                // via `style_footer`, so they have no click region). `q` inside a modal closes it
                // (injecting Esc reuses each modal's own close handler) rather than quitting.
                if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                    let clicked = app
                        .clickable
                        .iter()
                        .find(|region| {
                            region.row == mouse.row
                                && mouse.column >= region.col_start
                                && mouse.column < region.col_end
                        })
                        .map(|region| region.command);
                    if let Some(command) = clicked {
                        if command == Cmd::Quit && app.any_modal_open() {
                            synthetic_keys.push_back(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                            continue;
                        }
                        if let Some(code) = dispatch_command(
                            command,
                            &mut app,
                            &mut retry_queue,
                            &mut pending_claude,
                            &mut pending_lazygit,
                            &mut pending_pr_view,
                            &mut pending_pr_web,
                            &mut pending_repaint,
                        ) {
                            drop(app);
                            return Ok(code);
                        }
                        continue;
                    }
                }

                // Build-info modal: footer hints (`r` restart / `esc` close) are handled by the
                // hint-click injection above; the `[x]` button or a click outside closes it (a click
                // inside is inert, so you can select/scroll the JSON preview without it vanishing).
                // File explorer: click rows to select (a second click on a dir / the selected file
                // opens it), drag the divider to resize, wheel scrolls whichever pane is under the
                // cursor, `[x]`/outside closes.
                if app.explorer.is_some() && app.dropdown.is_none() && !app.show_help {
                    let (area, list_area, preview_area, divider_col, close_click, header_click) = {
                        let explorer = app.explorer.as_ref().unwrap();
                        (
                            explorer.area,
                            explorer.list_area,
                            explorer.preview_area,
                            explorer.divider_col,
                            explorer.close_click,
                            explorer.header_click.clone(),
                        )
                    };
                    let on_divider = mouse.column == divider_col
                        && mouse.row >= area.y
                        && mouse.row < area.y + area.height;
                    let shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
                    let over_preview = point_in(preview_area, mouse.column, mouse.row);
                    match mouse.kind {
                        // Shift+wheel over the preview scrolls it horizontally; plain wheel vertical.
                        MouseEventKind::ScrollDown if shift && over_preview => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.scroll_preview_h(6); }
                        }
                        MouseEventKind::ScrollUp if shift && over_preview => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.scroll_preview_h(-6); }
                        }
                        // Native horizontal wheel / trackpad.
                        MouseEventKind::ScrollRight => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.scroll_preview_h(6); }
                        }
                        MouseEventKind::ScrollLeft => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.scroll_preview_h(-6); }
                        }
                        MouseEventKind::ScrollDown => {
                            if over_preview {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.scroll_preview(3); }
                            } else if let Some(explorer) = app.explorer.as_mut() {
                                explorer.list_scroll = explorer.list_scroll.saturating_add(3);
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            if over_preview {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.scroll_preview(-3); }
                            } else if let Some(explorer) = app.explorer.as_mut() {
                                explorer.list_scroll = explorer.list_scroll.saturating_sub(3);
                            }
                        }
                        MouseEventKind::Down(MouseButton::Left) if on_divider => {
                            dragging_explorer_split = true;
                            if let Some(explorer) = app.explorer.as_mut() { explorer.set_split_from_col(mouse.column); }
                        }
                        MouseEventKind::Drag(MouseButton::Left) if dragging_explorer_split => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.set_split_from_col(mouse.column); }
                        }
                        MouseEventKind::Up(MouseButton::Left) if dragging_explorer_split => {
                            dragging_explorer_split = false;
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            // A click on a column header sorts by it (toggles direction on the active).
                            let clicked_header = header_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., key)| key);
                            let clicked_row = app
                                .explorer
                                .as_ref()
                                .and_then(|explorer| {
                                    explorer.rows_click.iter().find(|&&(row, start, end, _)| {
                                        mouse.row == row && mouse.column >= start && mouse.column < end
                                    })
                                    .map(|&(.., index)| index)
                                });
                            if let Some(key) = clicked_header {
                                app.set_explorer_sort(key);
                            } else if let Some(index) = clicked_row {
                                if let Some(explorer) = app.explorer.as_mut() {
                                    if explorer.selected == index {
                                        // Second click on the already-selected row opens it.
                                        explorer.enter();
                                    } else {
                                        explorer.selected = index;
                                        explorer.preview = None;
                                        explorer.focus = crate::explorer::ExplorerFocus::List;
                                    }
                                }
                            } else if region_hit(close_click, mouse.column, mouse.row)
                                || !point_in(area, mouse.column, mouse.row)
                            {
                                app.close_explorer();
                            } else if point_in(preview_area, mouse.column, mouse.row) {
                                if let Some(explorer) = app.explorer.as_mut() {
                                    explorer.focus = crate::explorer::ExplorerFocus::Preview;
                                }
                            }
                        }
                        _ => {}
                    }
                    let _ = list_area;
                    continue;
                }

                if app.show_build_info {
                    match mouse.kind {
                        // Plain wheel scrolls the preview (selection untouched, web-app style);
                        // Alt+wheel moves the selection like j/k, mirroring the main list.
                        MouseEventKind::ScrollDown => {
                            if mouse.modifiers.contains(KeyModifiers::ALT)
                                && app.build_info_tree.is_some()
                            {
                                app.build_info_tree_move(3);
                                let vp = app.build_info_viewport;
                                app.ensure_build_info_visible(vp);
                            } else {
                                app.build_info_scroll = app.build_info_scroll.saturating_add(3);
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            if mouse.modifiers.contains(KeyModifiers::ALT)
                                && app.build_info_tree.is_some()
                            {
                                app.build_info_tree_move(-3);
                                let vp = app.build_info_viewport;
                                app.ensure_build_info_visible(vp);
                            } else {
                                app.build_info_scroll = app.build_info_scroll.saturating_sub(3);
                            }
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            if region_hit(app.build_info_check_click, mouse.column, mouse.row) {
                                let now = now_unix();
                                drop(app);
                                tokio::spawn(run_update_check(Arc::clone(&app_state), now));
                                continue;
                            } else if region_hit(app.build_info_install_click, mouse.column, mouse.row)
                            {
                                if let Some((version, _)) = app.pending_release() {
                                    let dialog = AppState::release_confirm(version);
                                    app.confirm = Some(dialog);
                                }
                            } else if region_hit(app.build_info_fold_all_click, mouse.column, mouse.row) {
                                app.build_info_fold_all(false);
                            } else if region_hit(app.build_info_unfold_all_click, mouse.column, mouse.row) {
                                app.build_info_fold_all(true);
                            } else if let Some(index) = app
                                .build_info_tree_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., index)| index)
                            {
                                // Click a container row to select + fold it.
                                app.build_info_tree_selected = index;
                                app.build_info_toggle_selected();
                            } else if region_hit(app.build_info_close_click, mouse.column, mouse.row)
                                || !point_in(app.build_info_area, mouse.column, mouse.row)
                            {
                                app.show_build_info = false;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Version picker (pin sub-mode): click a `[pin]` button to select+confirm that
                // version, the `show older` toggle to reveal pre-floor versions, `[x]`/outside to
                // close. Handled before the normal changelog mouse so the buttons win.
                if app.show_changelog && app.changelog_pin_mode {
                    match mouse.kind {
                        MouseEventKind::ScrollDown => {
                            app.changelog_scroll = app.changelog_scroll.saturating_add(3);
                        }
                        MouseEventKind::ScrollUp => {
                            app.changelog_scroll = app.changelog_scroll.saturating_sub(3);
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            let clicked_version = app
                                .pin_row_click
                                .iter()
                                .find(|(row, start, end, _)| {
                                    mouse.row == *row && mouse.column >= *start && mouse.column < *end
                                })
                                .map(|(.., version)| version.clone());
                            let clicked_header = app
                                .pin_header_click
                                .iter()
                                .find(|(row, start, end, _)| {
                                    mouse.row == *row && mouse.column >= *start && mouse.column < *end
                                })
                                .map(|&(.., vis)| vis);
                            if let Some(version) = clicked_version {
                                let visible = app.pin_visible_indices();
                                if let Some(pos) = visible
                                    .iter()
                                    .position(|&idx| app.pin_releases[idx].version == version)
                                {
                                    app.pin_selected = pos;
                                }
                                if let Some(dialog) = app.pin_confirm_for_selected() {
                                    app.confirm = Some(dialog);
                                }
                            } else if let Some(vis) = clicked_header {
                                // Click a release header to select + expand it (accordion).
                                app.pin_selected = vis;
                                app.changelog_ensure_visible = true;
                            } else if region_hit(app.pin_toggle_click, mouse.column, mouse.row) {
                                app.pin_show_all = !app.pin_show_all;
                                let visible = app.pin_visible_indices();
                                app.pin_selected =
                                    app.pin_selected.min(visible.len().saturating_sub(1));
                            } else if region_hit(app.changelog_maximize_click, mouse.column, mouse.row) {
                                app.changelog_maximized = !app.changelog_maximized;
                            } else if region_hit(app.changelog_close_click, mouse.column, mouse.row)
                                || !point_in(app.changelog_area, mouse.column, mouse.row)
                            {
                                app.show_changelog = false;
                                app.changelog_pin_mode = false;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Changelog modal: click an accordion header to select + fold it, `[x]`/outside to
                // close, wheel scrolls (the scrollbar grab is handled by the generic handler above).
                if app.show_changelog {
                    match mouse.kind {
                        MouseEventKind::ScrollDown => {
                            app.changelog_scroll = app.changelog_scroll.saturating_add(3);
                        }
                        MouseEventKind::ScrollUp => {
                            app.changelog_scroll = app.changelog_scroll.saturating_sub(3);
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            if let Some(idx) = app
                                .changelog_header_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., idx)| idx)
                            {
                                app.changelog_selected = idx;
                                app.changelog_ensure_visible = true;
                                if let Some(release) = changelog::releases().get(idx) {
                                    let version = release.version.to_string();
                                    app.toggle_changelog_release(&version);
                                }
                            } else if region_hit(app.changelog_maximize_click, mouse.column, mouse.row) {
                                app.changelog_maximized = !app.changelog_maximized;
                            } else if region_hit(app.changelog_close_click, mouse.column, mouse.row)
                                || !point_in(app.changelog_area, mouse.column, mouse.row)
                            {
                                app.show_changelog = false;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Header dropdown: click an item to activate it, `[x]`/outside to close, wheel moves.
                if app.dropdown.is_some() {
                    match mouse.kind {
                        MouseEventKind::ScrollDown => app.dropdown_move(1),
                        MouseEventKind::ScrollUp => app.dropdown_move(-1),
                        MouseEventKind::Down(MouseButton::Left) => {
                            let action = app
                                .dropdown_action_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(_, _, _, action)| action);
                            if region_hit(app.dropdown_close_click, mouse.column, mouse.row)
                                || !point_in(app.dropdown_area, mouse.column, mouse.row)
                            {
                                app.close_dropdown();
                            } else if let Some(action) = action {
                                app.dropdown_run_action(action); // select/deselect-all or reset
                            } else if let Some(&(_, _, _, index)) = app
                                .dropdown_item_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                            {
                                if app.dropdown_activate(index) {
                                    app.close_dropdown();
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Settings modal: click a row label to select it, a radio chip to set that
                // value, [x] or anywhere outside to close. Everything else is swallowed so
                // clicks never fall through to the view behind.
                if app.show_settings {
                    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                        let tab_click = app
                            .settings_tab_click
                            .iter()
                            .find(|&&(row, start, end, _)| {
                                mouse.row == row && mouse.column >= start && mouse.column < end
                            })
                            .map(|&(.., tab)| tab);
                        let section_click = app
                            .settings_section_click
                            .iter()
                            .find(|&&(row, start, end, _)| {
                                mouse.row == row && mouse.column >= start && mouse.column < end
                            })
                            .map(|&(.., tab)| tab);
                        if region_hit(app.settings_close_click, mouse.column, mouse.row) {
                            app.show_settings = false;
                        } else if region_hit(app.settings_release_click, mouse.column, mouse.row) {
                            // The "vX.Y.Z available" line under Updates: confirm before replacing
                            // the running binary — unlike the corner notice, this one is easy to
                            // hit while browsing settings, so it asks first.
                            if let Some((version, _)) = app.pending_release() {
                                let dialog = AppState::release_confirm(version);
                                app.confirm = Some(dialog);
                            }
                        } else if region_hit(app.settings_search_click, mouse.column, mouse.row) {
                            app.settings_begin_search();
                        } else if let Some(tab) = tab_click {
                            app.settings_select_tab(tab);
                        } else if region_hit(
                            app.settings_collapse_all_click,
                            mouse.column,
                            mouse.row,
                        ) {
                            app.toggle_all_settings_sections();
                        } else if let Some(tab) = section_click {
                            // Click a header: focus it (it becomes the active item, no child) and
                            // expand/collapse it.
                            app.settings_on_header = Some(tab);
                            app.toggle_settings_section(tab);
                        } else if let Some((row_idx, option)) =
                            app.settings_hit_at(mouse.column, mouse.row)
                        {
                            app.settings_on_header = None;
                            app.settings_selected = row_idx;
                            app.settings_tab = AppState::settings_tab_of_row(row_idx);
                            let value_row = app::settings_row("Parallel value");
                            match option {
                                // The "Parallel value" chip is a dropdown trigger, not a radio —
                                // open the value dropdown anchored under the clicked chip.
                                Some(_) if row_idx == value_row => {
                                    app.open_dropdown(
                                        app::DropdownKind::ParallelValue,
                                        mouse.column + 1,
                                        mouse.row,
                                    );
                                }
                                // Clicking any radio chip just sets that value (clicking the
                                // already-active chip is a no-op — it never cycles).
                                Some(option_idx) => app.set_setting_option(row_idx, option_idx),
                                // Clicking the row label cycles to the next value (left→right,
                                // wrapping — e.g. the 3-radio theme).
                                None => app.toggle_selected_setting(),
                            }
                        } else if !point_in(app.settings_area, mouse.column, mouse.row) {
                            app.show_settings = false;
                        }
                    }
                    // The wheel scrolls the container freely (web-app style) — it moves the view
                    // offset, NOT the selection, and doesn't set `settings_ensure_visible`, so the
                    // render leaves the view where the wheel put it. A keyboard command re-snaps to
                    // the selected setting. The drawn scrollbar's drag is the generic handler above.
                    let step = wheel_step(mouse.modifiers, 3, 10);
                    match mouse.kind {
                        MouseEventKind::ScrollDown => {
                            app.settings_scroll = app.settings_scroll.saturating_add(step);
                        }
                        MouseEventKind::ScrollUp => {
                            app.settings_scroll = app.settings_scroll.saturating_sub(step);
                        }
                        _ => {}
                    }
                    continue;
                }

                // Confirmation dialog: the yes/no footer chips inject `y`/`n` (same handler as the
                // keys); the [x] button or a click outside cancels.
                if app.confirm.is_some() {
                    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                        // Click the copyable command line (e.g. return-to-latest) to copy it —
                        // without accepting or closing the dialog.
                        let copy_text = region_hit(app.confirm_copy_click, mouse.column, mouse.row)
                            .then(|| app.confirm.as_ref().and_then(|dialog| dialog.copy_line.clone()))
                            .flatten();
                        if let Some(text) = copy_text {
                            app.show_copy_toast(&text);
                            drop(app);
                            copy_to_clipboard(&text);
                            continue;
                        }
                        if let Some(hint) = app.hint_at(mouse.column, mouse.row) {
                            synthetic_keys.push_back(hint_key_event(hint));
                        } else if region_hit(app.confirm_close_click, mouse.column, mouse.row)
                            || !point_in(app.confirm_area, mouse.column, mouse.row)
                        {
                            app.confirm = None;
                        }
                    }
                    continue;
                }

                // Branch picker: click a branch to check it out (with the dirty confirmation), [x]
                // or outside to close.
                if app.branch_picker.is_some() {
                    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                        let row_idx = app
                            .branch_picker_click
                            .iter()
                            .find(|(row, _)| *row == mouse.row)
                            .map(|(_, idx)| *idx);
                        if region_hit(app.branch_picker_close_click, mouse.column, mouse.row)
                            || !point_in(app.branch_picker_area, mouse.column, mouse.row)
                        {
                            app.close_branch_picker();
                        } else if let Some(idx) = row_idx {
                            let chosen = app.branch_picker.as_ref().and_then(|picker| {
                                picker.filtered().get(idx).map(|name| (picker.repo_idx, name.to_string()))
                            });
                            if let Some((repo_idx, branch)) = chosen {
                                let dirty = app.repos[repo_idx]
                                    .lock()
                                    .unwrap()
                                    .details
                                    .as_ref()
                                    .map(|info| info.dirty_count)
                                    .unwrap_or(0);
                                app.close_branch_picker();
                                if dirty > 0 {
                                    app.confirm = Some(app::ConfirmDialog::simple(
                                        format!(
                                            "Working tree has {dirty} uncommitted change(s). Switch to '{branch}'? Non-conflicting changes carry over; git refuses if any would be overwritten."
                                        ),
                                        app::ConfirmAction::CheckoutBranch { repo_idx, branch },
                                        true,
                                    ));
                                } else {
                                    drop(app);
                                    tokio::spawn(run_checkout(Arc::clone(&app_state), repo_idx, branch, false));
                                    continue;
                                }
                            }
                        }
                    }
                    continue;
                }

                // Branch-filter modal: click a mode chip to switch modes, a row to apply+close
                // (matching the branch picker's single-click-to-choose), [x]/outside to close
                // without changes. Scrollbar drag is handled by the generic scroll-hit dispatch.
                // Org-coverage panel: click a tab to switch owner, a checkbox to select, a row to
                // move the cursor, the footer chips to run their command, [x] or outside to close.
                // Every event is swallowed while it's open — without this block clicks fall through
                // to the list underneath and silently move the selection there.
                if app.coverage_modal.is_some() {
                    match mouse.kind {
                        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                            let down = matches!(mouse.kind, MouseEventKind::ScrollDown);
                            if let Some(state) = app.coverage_modal.as_mut() {
                                state.scroll = if down {
                                    state.scroll.saturating_add(3)
                                } else {
                                    state.scroll.saturating_sub(3)
                                };
                            }
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            let tab_hit = app
                                .coverage_tab_click
                                .iter()
                                .find(|(row, start, end, _)| {
                                    *row == mouse.row && mouse.column >= *start && mouse.column < *end
                                })
                                .map(|(_, _, _, index)| *index);
                            let check_hit = app
                                .coverage_check_click
                                .iter()
                                .find(|(row, start, end, _)| {
                                    *row == mouse.row && mouse.column >= *start && mouse.column < *end
                                })
                                .map(|(_, _, _, index)| *index);
                            let row_hit = app
                                .coverage_rows_click
                                .iter()
                                .find(|(row, _)| *row == mouse.row)
                                .map(|(_, index)| *index);
                            let hint = app.hint_at(mouse.column, mouse.row);
                            if region_hit(app.coverage_close_click, mouse.column, mouse.row)
                                || !point_in(app.coverage_area, mouse.column, mouse.row)
                            {
                                app.close_coverage();
                            } else if let Some(index) = tab_hit {
                                if let Some(state) = app.coverage_modal.as_mut() {
                                    state.active_tab = index;
                                    state.selected = 0;
                                    state.scroll = 0;
                                }
                            } else if let Some(index) = check_hit {
                                if let Some(state) = app.coverage_modal.as_mut() {
                                    state.selected = index;
                                }
                                app.coverage_toggle_check();
                            } else if let Some(index) = row_hit {
                                if let Some(state) = app.coverage_modal.as_mut() {
                                    state.selected = index;
                                }
                            } else if let Some(key) = hint {
                                coverage_hint_action(
                                    &mut app,
                                    key,
                                    &mut pending_coverage,
                                    &mut pending_coverage_clone,
                                );
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                if app.branch_filter_modal.is_some() {
                    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                        let mode_hit = app
                            .branch_filter_mode_click
                            .iter()
                            .find(|(row, start, end, _)| {
                                *row == mouse.row && mouse.column >= *start && mouse.column < *end
                            })
                            .map(|(_, _, _, mode)| *mode);
                        let row_idx = app
                            .branch_filter_rows_click
                            .iter()
                            .find(|(row, _)| *row == mouse.row)
                            .map(|(_, idx)| *idx);
                        if region_hit(app.branch_filter_modal_close_click, mouse.column, mouse.row)
                            || !point_in(app.branch_filter_modal_area, mouse.column, mouse.row)
                        {
                            app.close_branch_filter();
                        } else if let Some(mode) = mode_hit {
                            if let Some(modal) = app.branch_filter_modal.as_mut() {
                                modal.mode = mode;
                                modal.selected = 0;
                                modal.scroll = 0;
                            }
                        } else if let Some(idx) = row_idx {
                            if let Some(modal) = app.branch_filter_modal.as_mut() {
                                modal.selected = idx;
                            }
                            app.branch_filter_apply_selected();
                        }
                    }
                    continue;
                }

                // Kebab (⋮) row menu: click an item to run it, the checkbox to toggle it, [x] or
                // outside to close. Scroll/other events are swallowed while it's open.
                if app.kebab.is_some() {
                    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                        let item = app
                            .kebab_click
                            .iter()
                            .find(|(row, _)| *row == mouse.row)
                            .map(|(_, index)| *index);
                        if region_hit(app.kebab_close_click, mouse.column, mouse.row)
                            || !point_in(app.kebab_area, mouse.column, mouse.row)
                        {
                            app.close_kebab();
                        } else if let Some(index) = item {
                            if let Some(menu) = app.kebab.as_mut() {
                                menu.selected = index;
                            }
                            if let Some(repo_idx) = kebab_activate(
                                &mut app,
                                &mut retry_queue,
                                &mut pending_claude,
                                &mut pending_lazygit,
                                &mut pending_coverage,
                            ) {
                                drop(app);
                                tokio::spawn(run_load_branches(Arc::clone(&app_state), repo_idx));
                                continue;
                            }
                        }
                    }
                    continue;
                }

                // Right-click a repo row opens its kebab (⋮) menu (the mouse counterpart of `.`).
                // Only over the bare list — never while an overlay/picker is up.
                if let MouseEventKind::Down(MouseButton::Right) = mouse.kind {
                    if !app.any_modal_open()
                        && app.dropdown.is_none()
                        && app.picker.is_none()
                        && app.finder.is_none()
                    {
                        if let Some(selection) = app.list_selection_at(mouse.column, mouse.row) {
                            app.selected = selection;
                            if let Some(idx) = app.selected_repo_index() {
                                app.open_kebab(idx);
                            }
                        }
                    }
                    continue;
                }

                // Copy menu: click an option to copy it, [x] or outside to close.
                if app.copy_menu.is_some() {
                    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                        if region_hit(app.copy_menu_close_click, mouse.column, mouse.row)
                            || !point_in(app.copy_menu_area, mouse.column, mouse.row)
                        {
                            app.copy_menu = None;
                        } else if let Some(index) = app.copy_menu_option_at(mouse.row) {
                            app.copy_menu = Some(index);
                            let text = app.repo_page_target().map(|row| app.copy_menu_text(&row));
                            app.copy_menu = None;
                            if let Some(text) = text {
                                app.show_copy_toast(&text);
                                drop(app);
                                copy_to_clipboard(&text);
                            }
                        }
                    }
                    continue;
                }

                // Base-branch picker: click an option to set the override, [x] or outside closes.
                if app.base_picker.is_some() {
                    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                        if region_hit(app.base_picker_close_click, mouse.column, mouse.row)
                            || !point_in(app.base_picker_area, mouse.column, mouse.row)
                        {
                            app.base_picker = None;
                        } else if let Some(index) = app.base_picker_option_at(mouse.row) {
                            if let Some(picker) = app.base_picker.as_mut() {
                                picker.selected = index;
                            }
                            if let Some((repo_index, _)) = app.confirm_base_picker() {
                                let repo = Arc::clone(&app.repos[repo_index]);
                                drop(app);
                                tokio::spawn(run_branch_stats(repo));
                                continue;
                            }
                        }
                    }
                    continue;
                }

                // PR viewer modal: the wheel scrolls; the `[x]`/outside-click closes. The scrollbar
                // drag is handled by the generic scrollbar handler above.
                if app.pr_modal.is_some() && !app.show_help {
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            // Tab-bar chip → switch tab.
                            let tab_hit = app
                                .pr_modal_tab_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., tab)| tab);
                            // Files-tab `raw/unified/split` view chip → set the render style.
                            let view_hit = app
                                .pr_files_view_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., view)| view);
                            // Checks row with a details URL → open it in the browser.
                            let check_url = app
                                .pr_checks_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|(.., url)| url.clone());
                            if let Some(tab) = tab_hit {
                                app.pr_modal_select_tab(tab);
                            } else if let Some(view) = view_hit {
                                if let Some(modal) = app.pr_modal.as_mut() {
                                    modal.files_view = view;
                                    modal.scroll = 0;
                                }
                            } else if let Some(url) = check_url {
                                drop(app);
                                open_url(&url);
                                continue;
                            } else if let Some(idx) = app
                                .pr_section_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(_, _, _, idx)| idx)
                            {
                                if let Some(modal) = app.pr_modal.as_mut() {
                                    modal.toggle_section(idx);
                                }
                            } else if region_hit(app.pr_collapse_all_click, mouse.column, mouse.row) {
                                if let Some(modal) = app.pr_modal.as_mut() {
                                    let collapse = !modal.all_collapsed();
                                    modal.set_all_collapsed(collapse);
                                }
                            } else if region_hit(app.pr_search_click, mouse.column, mouse.row) {
                                if let Some(modal) = app.pr_modal.as_mut() {
                                    modal.search_focused = true;
                                }
                            } else if region_hit(app.pr_modal_close_click, mouse.column, mouse.row)
                                || !point_in(app.pr_modal_area, mouse.column, mouse.row)
                            {
                                app.pr_modal = None;
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            let step = wheel_step(mouse.modifiers, 3, 10);
                            if let Some(modal) = app.pr_modal.as_mut() {
                                modal.scroll = modal.scroll.saturating_add(step);
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            let step = wheel_step(mouse.modifiers, 3, 10);
                            if let Some(modal) = app.pr_modal.as_mut() {
                                modal.scroll = modal.scroll.saturating_sub(step);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Diff modal: the wheel scrolls; clicks are ignored (esc/q closes it).
                // Skipped while help is open so the help overlay handles the mouse instead.
                if app.diff_modal.is_some() && !app.show_help {
                    let files_area = app.diff_files_area;
                    // Shift/Alt+wheel scrolls the file-list view (selection unchanged); a plain
                    // wheel over the file list moves the selection, and over the diff scrolls it.
                    // (Some terminals don't report Shift on the wheel, so Alt works too.)
                    let shift = mouse.modifiers.contains(KeyModifiers::SHIFT)
                        || mouse.modifiers.contains(KeyModifiers::ALT);
                    let over_files = mouse.row >= files_area.y
                        && mouse.row < files_area.y + files_area.height;
                    match mouse.kind {
                        MouseEventKind::ScrollDown => {
                            if shift {
                                app.diff_files_scroll(3);
                            } else if over_files {
                                if app.diff_modal_select(1) {
                                    drop(app);
                                    tokio::spawn(run_diff_modal_file(Arc::clone(&app_state)));
                                    continue;
                                }
                            } else if let Some(modal) = app.diff_modal.as_mut() {
                                modal.scroll = modal.scroll.saturating_add(3);
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            if shift {
                                app.diff_files_scroll(-3);
                            } else if over_files {
                                if app.diff_modal_select(-1) {
                                    drop(app);
                                    tokio::spawn(run_diff_modal_file(Arc::clone(&app_state)));
                                    continue;
                                }
                            } else if let Some(modal) = app.diff_modal.as_mut() {
                                modal.scroll = modal.scroll.saturating_sub(3);
                            }
                        }
                        // Click a status chip to filter, a file row to view its diff; [x] or
                        // outside the modal closes it.
                        MouseEventKind::Down(MouseButton::Left) => {
                            if region_hit(app.diff_modal_close_click, mouse.column, mouse.row)
                                || !point_in(app.diff_modal_area, mouse.column, mouse.row)
                            {
                                app.diff_modal = None;
                            } else if let Some(bucket) = app.diff_chip_at(mouse.column, mouse.row) {
                                if app.diff_modal_set_filter(bucket) {
                                    drop(app);
                                    tokio::spawn(run_diff_modal_file(Arc::clone(&app_state)));
                                    continue;
                                }
                            } else if let Some(index) = app.diff_modal_file_at(mouse.row) {
                                if app.diff_modal_select_index(index) {
                                    drop(app);
                                    tokio::spawn(run_diff_modal_file(Arc::clone(&app_state)));
                                    continue;
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Repo page: the wheel scrolls; a click selects a row, a double-click opens a
                // diff modal on a stash or a dirty branch/worktree. When restored, only events
                // inside the dock panel are handled here — events above it fall through to the
                // list/preview so the restored panel is master-detail (panel [4]).
                let in_repo_page = app.repo_page.is_some()
                    && !app.show_help
                    && (app.maximized == Some(Pane::RepoPage)
                        || point_in(app.dock_rect, mouse.column, mouse.row));
                if in_repo_page {
                    match mouse.kind {
                        MouseEventKind::ScrollDown => {
                            let step = wheel_step(
                                mouse.modifiers,
                                3,
                                app.repo_page_inner.height as usize,
                            );
                            app.repo_page_scroll = app.repo_page_scroll.saturating_add(step);
                        }
                        MouseEventKind::ScrollUp => {
                            let step = wheel_step(
                                mouse.modifiers,
                                3,
                                app.repo_page_inner.height as usize,
                            );
                            app.repo_page_scroll = app.repo_page_scroll.saturating_sub(step);
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            // A click anywhere in the panel focuses it (panel [4]).
                            app.focus = Pane::RepoPage;
                            let tab_click = app
                                .repo_page_tab_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., kind)| kind);
                            let pr_url = app
                                .repo_page_pr_click
                                .as_ref()
                                .filter(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|(_, _, _, url)| url.clone());
                            if region_hit(app.repo_page_window_click, mouse.column, mouse.row) {
                                app.toggle_maximized(Pane::RepoPage);
                            } else if region_hit(app.repo_page_back_click, mouse.column, mouse.row) {
                                app.close_repo_page();
                            } else if let Some((row, _, end)) =
                                app.page_cols_click.filter(|&(r, s, e)| {
                                    mouse.row == r && mouse.column >= s && mouse.column < e
                                })
                            {
                                let kind = app.repo_page_cols_dropdown_kind();
                                app.open_dropdown(kind, end, row);
                            } else if let Some((row, _, end)) =
                                app.page_sort_click.filter(|&(r, s, e)| {
                                    mouse.row == r && mouse.column >= s && mouse.column < e
                                })
                            {
                                app.open_dropdown(app::DropdownKind::PageSort, end, row);
                            } else if pr_url.is_some() {
                                // Click the HEAD row's `#N` to open the PR viewer modal.
                                if let Some(idx) = app.repo_page {
                                    if app.open_pr_modal_for_repo(idx) {
                                        drop(app);
                                        tokio::spawn(run_pr_view(Arc::clone(&app_state)));
                                        continue;
                                    }
                                }
                            } else if let Some(kind) = tab_click {
                                app.repo_page_select_tab(kind);
                            } else if let Some(tab) = app
                                .repo_page_section_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., tab)| tab)
                            {
                                // Click a flat-view section header to collapse/expand it.
                                app.toggle_repo_page_section(tab);
                            } else if let Some(selection) =
                                app.base_cell_at(mouse.column, mouse.row)
                            {
                                app.repo_page_selected = selection;
                                app.open_base_picker(selection);
                            } else if let Some(sort) =
                                app.repo_page_sort_at(mouse.column, mouse.row)
                            {
                                app.set_repo_page_sort(sort);
                            } else if let Some(selection) = app.repo_page_row_at(mouse.row) {
                                app.repo_page_selected = selection;
                                let double = last_click
                                    .map(|(when, previous)| {
                                        previous == selection
                                            && when.elapsed() < Duration::from_millis(400)
                                    })
                                    .unwrap_or(false);
                                if double {
                                    last_click = None;
                                    if let Some(source) = app.diff_source_for_selected() {
                                        app.open_diff_modal(source);
                                        let app_state_clone = Arc::clone(&app_state);
                                        drop(app);
                                        tokio::spawn(run_diff_modal(app_state_clone));
                                        continue;
                                    }
                                } else {
                                    last_click = Some((Instant::now(), selection));
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Keyboard viewer: click a key to inspect it, [x]/outside closes, wheel scrolls
                // the actions panel. Sits above the help modal, so it's gated first.
                if app.show_keyboard {
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            if region_hit(app.keyboard_close_click, mouse.column, mouse.row)
                                || !point_in(app.keyboard_area, mouse.column, mouse.row)
                            {
                                app.show_keyboard = false;
                                app.keyboard_selected = None;
                                app.keyboard_scroll = 0;
                            } else if let Some(code) = app
                                .keyboard_key_click
                                .iter()
                                .find(|(row, start, end, _)| {
                                    *row == mouse.row
                                        && mouse.column >= *start
                                        && mouse.column < *end
                                })
                                .map(|(_, _, _, code)| *code)
                            {
                                app.keyboard_selected = Some(code);
                                app.keyboard_mods = (false, false, false); // a click shows all chords
                                app.keyboard_scroll = 0;
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            app.keyboard_scroll = app.keyboard_scroll.saturating_add(3);
                        }
                        MouseEventKind::ScrollUp => {
                            app.keyboard_scroll = app.keyboard_scroll.saturating_sub(3);
                        }
                        _ => {}
                    }
                    continue;
                }

                // Keybindings editor: click a row to select, [set] to rebind, [x] to clear; the
                // close button / a click outside closes; the wheel moves the selection.
                if app.show_keybindings {
                    let at = |regions: &[(u16, u16, u16, usize)], col: u16, row: u16| {
                        regions
                            .iter()
                            .find(|(rr, start, end, _)| *rr == row && col >= *start && col < *end)
                            .map(|(_, _, _, idx)| *idx)
                    };
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            // A click anywhere first dismisses a pending capture/conflict/reset prompt.
                            app.keybindings_capture = None;
                            app.keybindings_conflict = None;
                            app.keybindings_reset_confirm = false;
                            if region_hit(app.keybindings_close_click, mouse.column, mouse.row)
                                || !point_in(app.keybindings_area, mouse.column, mouse.row)
                            {
                                app.close_keybindings();
                            } else if let Some(idx) =
                                at(&app.keybindings_set_click, mouse.column, mouse.row)
                            {
                                app.keybindings_select(idx);
                                let action = app.keybindings_selected_action();
                                app.keybindings_start_capture(action);
                            } else if let Some(idx) =
                                at(&app.keybindings_clear_click, mouse.column, mouse.row)
                            {
                                app.keybindings_select(idx);
                                app.keybindings_clear_selected();
                            } else if let Some(idx) =
                                at(&app.keybindings_row_click, mouse.column, mouse.row)
                            {
                                app.keybindings_select(idx);
                            }
                        }
                        MouseEventKind::ScrollDown => app.keybindings_move(3),
                        MouseEventKind::ScrollUp => app.keybindings_move(-3),
                        _ => {}
                    }
                    continue;
                }

                // Help modal: click a tab to switch, the [esc] button to close, or a link to open
                // it; the wheel scrolls.
                if app.show_help {
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            if let Some(tab) = app.help_tab_at(mouse.column, mouse.row) {
                                app.help_filter = None;
                                app.set_help_tab(tab);
                                app.help_scroll = 0;
                                app.save_state();
                            } else if region_hit(app.help_keyboard_click, mouse.column, mouse.row) {
                                app.show_keyboard = true;
                                app.keyboard_selected = None;
                                app.keyboard_scroll = 0;
                            } else if region_hit(app.help_remap_click, mouse.column, mouse.row) {
                                app.open_keybindings();
                            } else if region_hit(app.help_maximize_click, mouse.column, mouse.row) {
                                app.help_maximized = !app.help_maximized;
                            } else if app.help_close_at(mouse.column, mouse.row)
                                || !point_in(app.help_area, mouse.column, mouse.row)
                            {
                                app.show_help = false;
                            } else if app.help_notes_toggle_row == Some(mouse.row) {
                                // Expand/collapse the Notes link group.
                                app.help_notes_expanded = !app.help_notes_expanded;
                            } else if region_hit(app.cli_copy_click, mouse.column, mouse.row) {
                                let command = app.cli_builder.command();
                                app.show_toast("command copied");
                                drop(app);
                                copy_to_clipboard(&command);
                            } else if let Some(mode) = app
                                .cli_helpmode_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., mode)| mode)
                            {
                                // Click a help-display-mode chip (always / on hover / never).
                                app.cli_builder.help_mode = app::CliHelpMode::ALL[mode];
                                app.save_state();
                            } else if let Some(idx) = app
                                .cli_command_click
                                .iter()
                                .find(|&&(row, _)| row == mouse.row)
                                .map(|&(_, idx)| idx)
                            {
                                // Click a token in the built command to remove (uncheck) that flag.
                                app.cli_builder.set_on(idx, false);
                                app.cli_builder.selected = idx;
                            } else if let Some(idx) = app
                                .cli_flag_click
                                .iter()
                                .find(|&&(row, _)| row == mouse.row)
                                .map(|&(_, idx)| idx)
                            {
                                // Click a CLI-builder flag row: commit any edit, select, then toggle
                                // the checkbox (or edit a value flag).
                                app.cli_builder.editing = None;
                                app.cli_builder.selected = idx;
                                if app.cli_builder.enabled(idx) {
                                    match app::CLI_FLAGS[idx].kind {
                                        app::CliFlagKind::Toggle => app.cli_builder.toggle(idx),
                                        _ => {
                                            app.cli_builder.editing =
                                                Some(app.cli_builder.values[idx].clone());
                                        }
                                    }
                                }
                            } else if let Some((row_idx, option)) = app
                                .help_design_click
                                .iter()
                                .find(|&&(row, start, end, ..)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., row_idx, option)| (row_idx, option))
                            {
                                // Design System radios reuse the settings dispatch: a radio chip
                                // just sets that value; only the row label cycles.
                                match option {
                                    Some(opt) => app.set_setting_option(row_idx, opt),
                                    None => {
                                        app.settings_selected = row_idx;
                                        app.toggle_selected_setting();
                                    }
                                }
                            } else if let Some(section) = app
                                .help_design_tab_click
                                .iter()
                                .find(|&&(row, start, end, _)| {
                                    mouse.row == row && mouse.column >= start && mouse.column < end
                                })
                                .map(|&(.., section)| section)
                            {
                                // Click a Design System vertical tab to switch sections.
                                app.design_section = section;
                                app.help_scroll = 0;
                            } else if region_hit(app.help_preview_click, mouse.column, mouse.row) {
                                // Open the shared confirm dialog as a live preview with its own
                                // unique copy (accepting is a no-op — it just closes).
                                app.confirm = Some(app::ConfirmDialog {
                                    message: "This is the polygit confirm dialog — one component, \
                                              reused everywhere."
                                        .to_string(),
                                    action: app::ConfirmAction::Preview,
                                    danger: false,
                                    restore_files: Vec::new(),
                                    delete_files: Vec::new(),
                                    detail_lines: vec![
                                        "Every yes/no prompt routes through it:".to_string(),
                                        "delete a branch · drop a stash · remove a worktree"
                                            .to_string(),
                                        "discard changes · reset settings".to_string(),
                                        "Its yes/no are the shared footer-chip buttons —".to_string(),
                                        "hover-highlighted, click or press y / n.".to_string(),
                                    ],
                                    detail_title: Some("Design system preview".to_string()),
                                    copy_line: None,
                                });
                            } else if let Some(url) = app.help_link_at(mouse.row) {
                                drop(app);
                                open_url(&url);
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            app.help_scroll = app.help_scroll.saturating_add(3);
                        }
                        MouseEventKind::ScrollUp => {
                            app.help_scroll = app.help_scroll.saturating_sub(3);
                        }
                        _ => {}
                    }
                    continue;
                }

                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        // The filter bar: search box, active filter chips (+ their `×`), the
                        // "+ add filter" menu, and "reset filters".
                        if app.filter_search_click.is_some_and(|(r, s, e)| {
                            mouse.row == r && mouse.column >= s && mouse.column < e
                        }) {
                            app.begin_filter_input();
                            continue;
                        }
                        if app.filter_search_clear_click.is_some_and(|(r, s, e)| {
                            mouse.row == r && mouse.column >= s && mouse.column < e
                        }) {
                            app.filter = None;
                            continue;
                        }
                        if let Some(&(.., kind)) = app.filter_chip_remove_click.iter().find(|&&(r, s, e, _)| {
                            mouse.row == r && mouse.column >= s && mouse.column < e
                        }) {
                            app.clear_filter_kind(kind);
                            continue;
                        }
                        if let Some(&(row, _, end, kind)) = app.filter_chip_click.iter().find(|&&(r, s, e, _)| {
                            mouse.row == r && mouse.column >= s && mouse.column < e
                        }) {
                            app.open_filter_kind(kind, (end, row));
                            continue;
                        }
                        if let Some((row, _, end)) = app.filter_add_click.filter(|&(r, s, e)| {
                            mouse.row == r && mouse.column >= s && mouse.column < e
                        }) {
                            app.open_dropdown(app::DropdownKind::FilterAdd, end, row);
                            continue;
                        }
                        if app.filter_reset_click.is_some_and(|(r, s, e)| {
                            mouse.row == r && mouse.column >= s && mouse.column < e
                        }) {
                            app.reset_all_filters();
                            continue;
                        }
                        // The list header's `s sort ▾` / `t cols ▾` chips open dropdowns.
                        if let Some((row, _, end)) = app.list_cols_click.filter(|&(r, s, e)| {
                            mouse.row == r && mouse.column >= s && mouse.column < e
                        }) {
                            app.open_dropdown(app::DropdownKind::ListColumns, end, row);
                            continue;
                        }
                        if let Some((row, _, end)) = app.list_sort_click.filter(|&(r, s, e)| {
                            mouse.row == r && mouse.column >= s && mouse.column < e
                        }) {
                            app.open_dropdown(app::DropdownKind::ListSort, end, row);
                            continue;
                        }
                        // Click-to-focus: a click inside the panes focuses whichever panel it hit.
                        if point_in(app.list_area, mouse.column, mouse.row) {
                            app.focus_pane(Pane::List);
                        } else if point_in(app.preview_area, mouse.column, mouse.row) {
                            // The right pane stacks info (top) over result (bottom); the divider row
                            // splits them when both show, otherwise the visible one wins.
                            let above_divider = app
                                .preview_divider_row
                                .is_none_or(|divider| mouse.row < divider);
                            app.focus_pane(if above_divider { Pane::Info } else { Pane::Result });
                        }
                        // Footer status-bar commands are handled globally above (before the modal
                        // branches), so here we only handle the panes' own hits.
                        if let Some(column) = app.header_sort_at(mouse.column, mouse.row) {
                            // Click a column header to sort by it (re-click flips direction).
                            app.set_sort(column);
                        } else if let Some(action) = app.info_action_at(mouse.column, mouse.row) {
                            // Click an info-block link / copy button / expandable value.
                            match action {
                                InfoAction::OpenUrl(url) => open_url(&url),
                                InfoAction::OpenPr => {
                                    // The info panel's "Pull Request" value opens the PR viewer modal
                                    // (its trailing ↗ button uses OpenUrl to open the browser instead).
                                    if let Some(idx) = app.selected_repo_index() {
                                        if app.open_pr_modal_for_repo(idx) {
                                            drop(app);
                                            tokio::spawn(run_pr_view(Arc::clone(&app_state)));
                                            continue;
                                        }
                                    }
                                }
                                InfoAction::CopyText(text) => {
                                    app.show_copy_toast(&text);
                                    copy_to_clipboard(&text);
                                }
                                InfoAction::CopyPreviewLog(repo_idx) => {
                                    if let Some(repo) = app.repos.get(repo_idx) {
                                        let state = repo.lock().unwrap();
                                        let text = if app.right_view == RightView::Diff
                                            && app.pane_diff_view != ResultDiffView::Log
                                        {
                                            state
                                                .diff
                                                .as_ref()
                                                .map(|lines| lines.join("\n"))
                                                .unwrap_or_default()
                                        } else {
                                            state
                                                .log
                                                .lines()
                                                .iter()
                                                .cloned()
                                                .collect::<Vec<_>>()
                                                .join("\n")
                                        };
                                        let copy_text = if text.trim().is_empty() {
                                            state.path.display().to_string()
                                        } else {
                                            text
                                        };
                                        drop(state);
                                        if !copy_text.is_empty() {
                                            app.show_copy_toast(&copy_text);
                                            copy_to_clipboard(&copy_text);
                                        }
                                    }
                                }
                                InfoAction::RunSwitch(base) => {
                                    // The info panel is always about the selected repo — switch it
                                    // to the clicked candidate and pull.
                                    if let Some(idx) = app.selected_repo_index() {
                                        app.pending_switch.push((idx, base));
                                    }
                                }
                                InfoAction::ToggleExpand(field) => app.toggle_info_expanded(&field),
                                InfoAction::OpenAuthorProfile(path, sha, email) => {
                                    match app.author_cache.get(&email).cloned() {
                                        Some(Some(login)) => {
                                            drop(app);
                                            open_url(&format!("https://github.com/{login}"));
                                        }
                                        Some(None) => {
                                            app.show_toast("no linked GitHub account for this commit's author email");
                                        }
                                        None => {
                                            drop(app);
                                            tokio::spawn(run_author_lookup(Arc::clone(&app_state), path, sha, email));
                                        }
                                    }
                                    continue;
                                }
                            }
                        } else if let Some(repo_idx) = app
                            .kebab_open_click
                            .iter()
                            .find(|(row, start, end, _)| {
                                mouse.row == *row && mouse.column >= *start && mouse.column < *end
                            })
                            .map(|(_, _, _, repo_idx)| *repo_idx)
                        {
                            // Click the rightmost `⋮` to open that repo's kebab menu.
                            app.open_kebab(repo_idx);
                        } else if let Some(repo_idx) = app
                            .fav_cell_click
                            .iter()
                            .find(|(row, start, end, _)| {
                                mouse.row == *row && mouse.column >= *start && mouse.column < *end
                            })
                            .map(|(_, _, _, repo_idx)| *repo_idx)
                        {
                            // Click the favorites column's star to toggle that repo's favorite.
                            app.toggle_favorite(repo_idx);
                        } else if let Some(repo_idx) = app
                            .pr_cell_click
                            .iter()
                            .find(|(row, start, end, _)| {
                                mouse.row == *row && mouse.column >= *start && mouse.column < *end
                            })
                            .map(|(_, _, _, repo_idx)| *repo_idx)
                        {
                            // Click the PR column's `#N` to open the PR viewer modal.
                            if app.open_pr_modal_for_repo(repo_idx) {
                                drop(app);
                                tokio::spawn(run_pr_view(Arc::clone(&app_state)));
                                continue;
                            }
                        } else {
                            let on_divider = (i32::from(mouse.column)
                                - i32::from(app.divider_col))
                            .abs()
                                <= 1
                                && mouse.row >= app.main_area.y
                                && mouse.row < app.main_area.y + app.main_area.height
                                // The panes' top-border buttons sit near the divider column — let a
                                // click on a button win over the divider grab.
                                && !app.title_button_hit(mouse.column, mouse.row);
                            if on_divider {
                                dragging_divider = true;
                            } else if let Some(selection) = app
                                .list_selection_at(mouse.column, mouse.row)
                                .or_else(|| app.list_footer_selection_at(mouse.column, mouse.row))
                            {
                                app.selected = selection;
                                app.user_navigated = true;
                                app.result_overlay = false;
                                app.right_view = RightView::Diff;
                                app.pane_diff_view = ResultDiffView::Log;
                                if app.toggle_selected_header() {
                                    // Click a folder / group header: select it and toggle
                                    // collapse (no double-click semantics on headers).
                                    last_click = None;
                                } else {
                                    // Synthesize double-click → open the repo page.
                                    let double = last_click
                                        .map(|(when, previous)| {
                                            previous == selection
                                                && when.elapsed() < Duration::from_millis(400)
                                        })
                                        .unwrap_or(false);
                                    if double && app.selected_repo_index().is_some() {
                                        app.open_repo_page();
                                        last_click = None;
                                    } else {
                                        last_click = Some((Instant::now(), selection));
                                    }
                                }
                            }
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if dragging_divider {
                            app.set_split_from_col(mouse.column);
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        dragging_divider = false;
                    }
                    MouseEventKind::ScrollUp => {
                        if mouse.column < app.divider_col {
                            // Plain wheel scrolls the list view (selection untouched, web-app
                            // style); Alt+wheel moves the selection like the Up key.
                            let viewport = app.list_rows_area.height as usize;
                            if mouse.modifiers.contains(KeyModifiers::ALT) {
                                app.nav_up();
                                app.ensure_list_selection_visible(viewport);
                            } else {
                                app.scroll_list(-WHEEL_LIST_STEP, viewport);
                            }
                        } else if point_in(app.info_area, mouse.column, mouse.row)
                            && app.info_total > app.info_viewport
                        {
                            // Cursor over the info pane ([2]): scroll it, not the log below.
                            let step = wheel_step(mouse.modifiers, 3, app.info_viewport);
                            if let Some(repo_idx) = app.selected_repo_index() {
                                let mut state = app.repos[repo_idx].lock().unwrap();
                                state.info_scroll = state.info_scroll.saturating_sub(step);
                            }
                        } else if let Some(repo_idx) = app.selected_repo_index() {
                            let step = wheel_step(mouse.modifiers, 3, app.preview_viewport);
                            let mut state = app.repos[repo_idx].lock().unwrap();
                            state.auto_scroll = false;
                            state.preview_scroll = state.preview_scroll.saturating_sub(step);
                        }
                    }
                    MouseEventKind::ScrollDown => {
                        if mouse.column < app.divider_col {
                            let viewport = app.list_rows_area.height as usize;
                            if mouse.modifiers.contains(KeyModifiers::ALT) {
                                app.nav_down();
                                app.ensure_list_selection_visible(viewport);
                            } else {
                                app.scroll_list(WHEEL_LIST_STEP, viewport);
                            }
                        } else if point_in(app.info_area, mouse.column, mouse.row)
                            && app.info_total > app.info_viewport
                        {
                            let step = wheel_step(mouse.modifiers, 3, app.info_viewport);
                            let max_scroll = app.info_total.saturating_sub(app.info_viewport);
                            if let Some(repo_idx) = app.selected_repo_index() {
                                let mut state = app.repos[repo_idx].lock().unwrap();
                                state.info_scroll = (state.info_scroll + step).min(max_scroll);
                            }
                        } else if let Some(repo_idx) = app.selected_repo_index() {
                            // Clamp to the real content (works for log AND diff views) so wheel-up
                            // responds immediately instead of undoing invisible over-scroll.
                            let step = wheel_step(mouse.modifiers, 3, app.preview_viewport);
                            let max_scroll =
                                app.preview_total.saturating_sub(app.preview_viewport);
                            let mut state = app.repos[repo_idx].lock().unwrap();
                            state.auto_scroll = false;
                            state.preview_scroll = (state.preview_scroll + step).min(max_scroll);
                        }
                    }
                    _ => {}
                }
            }
            Event::Key(key) => {
                let mut app = app_state.lock().unwrap();

                // Update notice: keyboard counterpart to the clickable action / `[x]`. Handled
                // first so it works over any view or modal, mirroring the always-on mouse handler.
                // `Ctrl-R` puts you on the newest build — a staged binary reloads straight away, a
                // published release downloads and installs first (then auto-reloads via
                // `pin_auto_reload`). `Ctrl-X` dismisses the notice.
                if app.update_available && !app.update_dismissed {
                    if key.code == KeyCode::Char('r')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(RELOAD_EXIT);
                    }
                    if key.code == KeyCode::Char('x')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        app.update_dismissed = true;
                        continue;
                    }
                } else if let Some(version) =
                    app.undismissed_release().map(|(version, _)| version.to_string())
                {
                    if key.code == KeyCode::Char('r')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        // Already downloading — let it finish instead of racing a second install
                        // onto the same binary.
                        let idle = app.pin_status.is_none();
                        drop(app);
                        if idle {
                            spawn_confirm_action(&app_state, ConfirmAction::PinVersion { version });
                        }
                        continue;
                    }
                    if key.code == KeyCode::Char('x')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        app.release_dismissed = Some(version);
                        continue;
                    }
                }

                // Force a full terminal repaint. Fixed (not remappable, not in the keybindings
                // table), like Esc/q/Ctrl-C/Ctrl-R/Ctrl-X above — handled here, before every
                // modal/leader/filter-input gate, so it always works no matter what's open.
                if key.code == KeyCode::Char('l') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    pending_repaint = true;
                    continue;
                }

                // Perf overlay. Fixed like the repaint above, and global on purpose: the frames
                // worth measuring are often the ones with a modal or the repo page open, so a
                // toggle gated behind the list view could not reach them. `Ctrl+T` (timing) —
                // `Ctrl+P` is the fuzzy finder and handling it here would shadow it everywhere.
                // Alt+arrows nudge the perf panel. Placed ABOVE the floating explorer's own
                // Alt+arrow handler and gated on the panel being open: the rule is that Alt+arrows
                // move the topmost floating surface, and the panel is topmost by construction.
                // Without the gate this would shadow the explorer everywhere.
                if app.perf.overlay
                    && key.modifiers.contains(KeyModifiers::ALT)
                    && matches!(
                        key.code,
                        KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down
                    )
                {
                    // Two cells horizontally, one vertically — a cell is about twice as tall as it
                    // is wide, so equal steps do not feel equal.
                    let (dx, dy) = match key.code {
                        KeyCode::Left => (-2, 0),
                        KeyCode::Right => (2, 0),
                        KeyCode::Up => (0, -1),
                        _ => (0, 1),
                    };
                    let bounds = app.frame_area;
                    let size = (app.perf_panel_rect.width, app.perf_panel_rect.height);
                    if size.0 > 0 && size.1 > 0 {
                        let mut window = tuilith::float::Window::new(
                            app.perf.placement.placement(),
                            size,
                            (1, 1),
                        );
                        window.nudge(dx, dy, bounds);
                        app.perf.placement.set_placement(window.placement());
                        app.save_state();
                    }
                    continue;
                }

                if key.code == KeyCode::Char('t') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    app.perf.toggle_overlay();
                    let state = if app.perf.overlay { "on" } else { "off" };
                    app.show_toast(format!("perf overlay {state}"));
                    continue;
                }

                // Filter input mode
                if app.filter_input_mode {
                    match key.code {
                        KeyCode::Esc => app.cancel_filter_input(),
                        KeyCode::Enter => app.commit_filter_input(),
                        KeyCode::Backspace => {
                            if let Some(ref mut filter) = app.filter {
                                filter.pop();
                                if filter.is_empty() {
                                    app.filter = None;
                                }
                            }
                            app.select_first_filtered_row();
                        }
                        KeyCode::Char(ch) => {
                            app.filter.get_or_insert_with(String::new).push(ch);
                            app.select_first_filtered_row();
                        }
                        _ => {}
                    }
                    continue;
                }

                // Keyboard viewer: capture every keypress to highlight that key + list its
                // actions. Esc closes and stops listening; Ctrl-C still quits (safety, matching
                // every other modal here).
                if app.show_keyboard {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    if key.code == KeyCode::Esc {
                        app.show_keyboard = false;
                        app.keyboard_selected = None;
                        app.keyboard_scroll = 0;
                    } else if let Some(code) = keymap::keycode_to_code(key.code, key.modifiers) {
                        app.keyboard_selected = Some(code);
                        // The held modifiers filter the actions panel to that exact chord. An
                        // uppercase char implies Shift even when the terminal drops the SHIFT bit;
                        // pressing a bare modifier key itself carries no chord (mods stay clear).
                        let bare_modifier = matches!(
                            key.code,
                            KeyCode::Modifier(_)
                        );
                        let shift = !bare_modifier
                            && (key.modifiers.contains(KeyModifiers::SHIFT)
                                || matches!(key.code, KeyCode::Char(ch) if ch.is_ascii_uppercase()));
                        app.keyboard_mods = (
                            shift,
                            !bare_modifier && key.modifiers.contains(KeyModifiers::CONTROL),
                            !bare_modifier && key.modifiers.contains(KeyModifiers::ALT),
                        );
                        app.keyboard_scroll = 0;
                    }
                    continue;
                }

                // Keybindings editor: capture mode binds the next key; a conflict/reset prompt takes
                // y/n; otherwise j/k navigate, enter/r rebind, c clear, d default, R reset all, esc close.
                if app.show_keybindings {
                    // Ctrl-C still quits — except mid-capture, where it would be the bind target.
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                        && app.keybindings_capture.is_none()
                    {
                        drop(app);
                        return Ok(130);
                    }
                    if app.keybindings_capture.is_some() {
                        // The next real key becomes the binding; a bare modifier press is ignored.
                        if key.code == KeyCode::Esc {
                            app.keybindings_capture = None;
                        } else if !matches!(key.code, KeyCode::Modifier(_)) {
                            let chord = keybindings::KeyChord::from_event(&key);
                            app.keybindings_apply_capture(chord);
                        }
                        continue;
                    }
                    if app.keybindings_conflict.is_some() {
                        match key.code {
                            KeyCode::Char('y') | KeyCode::Enter => app.keybindings_resolve_conflict(true),
                            KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => {
                                app.keybindings_resolve_conflict(false);
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if app.keybindings_reset_confirm {
                        match key.code {
                            KeyCode::Char('y') | KeyCode::Enter => app.keybindings_reset_all(),
                            _ => app.keybindings_reset_confirm = false,
                        }
                        continue;
                    }
                    let viewport = app.keybindings_inner.height.max(1) as isize;
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.close_keybindings(),
                        KeyCode::Char('j') | KeyCode::Down => app.keybindings_move(1),
                        KeyCode::Char('k') | KeyCode::Up => app.keybindings_move(-1),
                        KeyCode::Char('g') | KeyCode::Home => app.keybindings_move(isize::MIN),
                        KeyCode::Char('G') | KeyCode::End => app.keybindings_move(isize::MAX),
                        KeyCode::PageDown => app.keybindings_move(viewport),
                        KeyCode::PageUp => app.keybindings_move(-viewport),
                        KeyCode::Enter | KeyCode::Char('r') => {
                            let action = app.keybindings_selected_action();
                            app.keybindings_start_capture(action);
                        }
                        KeyCode::Char('c') => app.keybindings_clear_selected(),
                        KeyCode::Char('d') => app.keybindings_reset_selected(),
                        KeyCode::Char('R') => app.keybindings_reset_confirm = true,
                        _ => {}
                    }
                    continue;
                }

                // File explorer (skip while a dropdown is open over it — the dropdown gate below wins).
                // List: arrows/jk move · ←/h up a dir · →/l/⏎ open dir or focus preview · tab pane ·
                // [/] resize · / find · t cols · s sort · d dates · esc/q close. Preview-focused: ←/→
                // scroll horizontally.
                if app.explorer.is_some() && app.dropdown.is_none() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    // Finder mode: keys feed the fuzzy query until it's committed or dismissed.
                    let finder_open = app.explorer.as_ref().is_some_and(|explorer| explorer.finder.is_some());
                    if finder_open {
                        match key.code {
                            KeyCode::Esc => {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.close_finder(); }
                            }
                            KeyCode::Enter => {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.finder_commit(); }
                            }
                            KeyCode::Backspace => {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.finder_backspace(); }
                            }
                            KeyCode::Down => {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.finder_move(1); }
                            }
                            KeyCode::Up => {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.finder_move(-1); }
                            }
                            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.finder_push(ch); }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    let preview_focus = app
                        .explorer
                        .as_ref()
                        .map(|explorer| explorer.focus == explorer::ExplorerFocus::Preview)
                        .unwrap_or(false);
                    let page = app.explorer.as_ref().map(|e| e.preview_area.height.max(1) as isize).unwrap_or(10);
                    let anchor = app.explorer.as_ref().map(|e| (e.area.y + 1, e.area.x + 30)).unwrap_or((1, 30));
                    let floating = app.explorer.as_ref().is_some_and(|e| e.mode == explorer::SurfaceMode::Floating);
                    // Floating window: Alt+arrows move it; Alt+Shift+arrows resize it (mouse
                    // drag on the title bar / resize grip is the primary way).
                    if floating && key.modifiers.contains(KeyModifiers::ALT) {
                        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                        let bounds = app.dock_full_area;
                        // Two cells horizontally, one vertically — a cell is about twice as tall
                        // as it is wide, so equal steps do not feel equal.
                        let delta = match key.code {
                            KeyCode::Left => Some((-2_i32, 0_i32)),
                            KeyCode::Right => Some((2, 0)),
                            KeyCode::Up => Some((0, -1)),
                            KeyCode::Down => Some((0, 1)),
                            _ => None,
                        };
                        if let Some((dx, dy)) = delta {
                            if let Some(explorer) = app.explorer.as_mut() {
                                if shift {
                                    explorer.resize_floating_step(dx, dy, bounds);
                                } else {
                                    explorer.nudge_floating(dx, dy, bounds);
                                }
                            }
                            app.store_explorer_geometry();
                            app.save_state();
                            continue;
                        }
                    }
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.close_explorer(),
                        KeyCode::Tab | KeyCode::BackTab => {
                            if let Some(explorer) = app.explorer.as_mut() {
                                explorer.focus = match explorer.focus {
                                    explorer::ExplorerFocus::List => explorer::ExplorerFocus::Preview,
                                    explorer::ExplorerFocus::Preview => explorer::ExplorerFocus::List,
                                };
                            }
                        }
                        KeyCode::Char('[') => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.adjust_split(-0.03); }
                        }
                        KeyCode::Char(']') => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.adjust_split(0.03); }
                        }
                        // Fuzzy file finder.
                        KeyCode::Char('/') => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.open_finder(); }
                        }
                        // Column picker / sort picker dropdowns (same machinery as the main panels).
                        KeyCode::Char('t') => app.open_dropdown(app::DropdownKind::ExplorerColumns, anchor.1, anchor.0),
                        KeyCode::Char('s') => app.open_dropdown(app::DropdownKind::ExplorerSort, anchor.1, anchor.0),
                        // Toggle relative ↔ absolute date stamps.
                        KeyCode::Char('d') => app.toggle_explorer_date_format(),
                        // Toggle tree ⇄ flat view; +/- step the tree expansion level.
                        KeyCode::Char('v') => app.toggle_explorer_tree_mode(),
                        KeyCode::Char('+') | KeyCode::Char('=') => app.explorer_expand_level(true),
                        KeyCode::Char('-') => app.explorer_expand_level(false),
                        // Show / hide .gitignored entries (hidden by default).
                        KeyCode::Char('i') => app.toggle_explorer_gitignored(),
                        // Pin (dock as a panel) ⇄ float (a draggable/resizable window).
                        KeyCode::Char('p') => app.toggle_explorer_pin(),
                        // Open help over the explorer (its Hotkeys tab shows the explorer's keys).
                        KeyCode::Char('?') => app.show_help = true,
                        // Down / up — drive the preview when it's focused, else the list.
                        KeyCode::Char('j') | KeyCode::Down => {
                            if preview_focus {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.scroll_preview(1); }
                            } else if let Some(explorer) = app.explorer.as_mut() { explorer.move_selection(1); }
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            if preview_focus {
                                if let Some(explorer) = app.explorer.as_mut() { explorer.scroll_preview(-1); }
                            } else if let Some(explorer) = app.explorer.as_mut() { explorer.move_selection(-1); }
                        }
                        KeyCode::PageDown => {
                            if let Some(explorer) = app.explorer.as_mut() {
                                if preview_focus { explorer.scroll_preview(page); } else { explorer.move_selection(page); }
                            }
                        }
                        KeyCode::PageUp => {
                            if let Some(explorer) = app.explorer.as_mut() {
                                if preview_focus { explorer.scroll_preview(-page); } else { explorer.move_selection(-page); }
                            }
                        }
                        KeyCode::Char('g') | KeyCode::Home => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.select_first(); }
                        }
                        KeyCode::Char('G') | KeyCode::End => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.select_last(); }
                        }
                        // Backspace goes up a directory (flat) / collapses-or-jumps-to-parent (tree).
                        KeyCode::Backspace => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.nav_left(); }
                        }
                        // Left/right: preview-focused → horizontal scroll; list-focused → collapse /
                        // up-dir (tree/flat) and expand / open.
                        KeyCode::Char('h') | KeyCode::Left => {
                            if let Some(explorer) = app.explorer.as_mut() {
                                if preview_focus { explorer.scroll_preview_h(-8); } else { explorer.nav_left(); }
                            }
                        }
                        KeyCode::Char('l') | KeyCode::Right => {
                            if let Some(explorer) = app.explorer.as_mut() {
                                if preview_focus { explorer.scroll_preview_h(8); } else { explorer.nav_right(); }
                            }
                        }
                        KeyCode::Enter => {
                            if let Some(explorer) = app.explorer.as_mut() { explorer.enter(); }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Confirmation dialog: y/Enter confirm, n/Esc/q cancel.
                if app.confirm.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Enter => {
                            let action = app.confirm.take().map(|dialog| dialog.action);
                            if let Some(action) = action {
                                drop(app);
                                spawn_confirm_action(&app_state, action);
                                continue;
                            }
                        }
                        KeyCode::Char('n') | KeyCode::Char('q') | KeyCode::Esc => {
                            app.confirm = None;
                        }
                        _ => {}
                    }
                    continue;
                }

                // Build-info modal: Ctrl-C quits, `r` exec-restarts, esc/q close. The settings
                // preview is a collapsible tree — j/k move, ←/→ collapse/expand, space/enter fold,
                // -/+ fold/unfold all (falls back to plain scroll when the file isn't valid JSON).
                if app.show_build_info {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    if key.code == KeyCode::Char('r') {
                        drop(app);
                        return Ok(RELOAD_EXIT);
                    }
                    // `p` opens the version picker (changelog modal in pin sub-mode) and kicks off
                    // the live release fetch. Disabled where self-install isn't supported.
                    if key.code == KeyCode::Char('p')
                        && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && update::current_target().is_some()
                    {
                        app.open_pin_picker();
                        drop(app);
                        tokio::spawn(run_fetch_releases(Arc::clone(&app_state)));
                        continue;
                    }
                    let tree = app.build_info_tree.is_some();
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.show_build_info = false,
                        KeyCode::Char('j') | KeyCode::Down if tree => app.build_info_tree_move(1),
                        KeyCode::Char('k') | KeyCode::Up if tree => app.build_info_tree_move(-1),
                        KeyCode::PageDown if tree => app.build_info_tree_move(10),
                        KeyCode::PageUp if tree => app.build_info_tree_move(-10),
                        KeyCode::Char('g') | KeyCode::Home if tree => app.build_info_tree_selected = 0,
                        KeyCode::Char('G') | KeyCode::End if tree => app.build_info_tree_move(isize::MAX),
                        KeyCode::Right | KeyCode::Char('l') if tree => app.build_info_tree_expand(),
                        KeyCode::Left | KeyCode::Char('h') if tree => {
                            app.build_info_tree_collapse_or_parent()
                        }
                        KeyCode::Char(' ') | KeyCode::Enter if tree => {
                            app.build_info_toggle_selected()
                        }
                        KeyCode::Char('-') if tree => app.build_info_fold_all(false),
                        KeyCode::Char('+') | KeyCode::Char('=') if tree => {
                            app.build_info_fold_all(true)
                        }
                        // Plain-scroll fallback (no tree).
                        KeyCode::Char('j') | KeyCode::Down => {
                            app.build_info_scroll = app.build_info_scroll.saturating_add(1)
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            app.build_info_scroll = app.build_info_scroll.saturating_sub(1)
                        }
                        KeyCode::PageDown => {
                            app.build_info_scroll = app.build_info_scroll.saturating_add(10)
                        }
                        KeyCode::PageUp => {
                            app.build_info_scroll = app.build_info_scroll.saturating_sub(10)
                        }
                        KeyCode::Char('g') | KeyCode::Home => app.build_info_scroll = 0,
                        _ => {}
                    }
                    if tree {
                        let vp = app.build_info_viewport;
                        app.ensure_build_info_visible(vp);
                    }
                    continue;
                }

                // Version picker (changelog modal in pin sub-mode): j/k select, a toggles older
                // versions, enter/p pins the selected one (via a confirm), esc/q close. Handled
                // before the normal changelog keys so they don't fight.
                if app.show_changelog && app.changelog_pin_mode {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    let visible = app.pin_visible_indices();
                    let last = visible.len().saturating_sub(1);
                    // Selection keys snap the selection into view next render; the wheel scrolls free.
                    if matches!(
                        key.code,
                        KeyCode::Char('j') | KeyCode::Char('k') | KeyCode::Char('g')
                            | KeyCode::Char('G') | KeyCode::Up | KeyCode::Down | KeyCode::Home
                            | KeyCode::End | KeyCode::Char('a')
                    ) {
                        app.changelog_ensure_visible = true;
                    }
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => {
                            app.show_changelog = false;
                            app.changelog_pin_mode = false;
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            app.pin_selected = (app.pin_selected + 1).min(last);
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            app.pin_selected = app.pin_selected.saturating_sub(1);
                        }
                        KeyCode::Char('g') | KeyCode::Home => app.pin_selected = 0,
                        KeyCode::Char('G') | KeyCode::End => app.pin_selected = last,
                        KeyCode::Char('a') => {
                            app.pin_show_all = !app.pin_show_all;
                            let visible = app.pin_visible_indices();
                            app.pin_selected = app.pin_selected.min(visible.len().saturating_sub(1));
                        }
                        KeyCode::Char('m') => app.changelog_maximized = !app.changelog_maximized,
                        KeyCode::Enter | KeyCode::Char('p') => {
                            if let Some(dialog) = app.pin_confirm_for_selected() {
                                app.confirm = Some(dialog);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Changelog / What's New modal: Ctrl-C quits, esc/q closes. Full changelog: j/k move
                // the selected release, space/enter folds it, g/G jump. What's New: pure scroll.
                if app.show_changelog {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    // `p` jumps to the version picker (pin a release) from the changelog dialog.
                    if key.code == KeyCode::Char('p')
                        && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && update::current_target().is_some()
                    {
                        app.open_pin_picker();
                        drop(app);
                        tokio::spawn(run_fetch_releases(Arc::clone(&app_state)));
                        continue;
                    }
                    let releases = changelog::releases();
                    let last = releases.len().saturating_sub(1);
                    let whats_new = app.changelog_whats_new;
                    // Selection/fold keys snap the selection into view next render; PageUp/Down and
                    // the wheel scroll freely (no snap-back).
                    if matches!(
                        key.code,
                        KeyCode::Char('j') | KeyCode::Char('k') | KeyCode::Char('g')
                            | KeyCode::Char('G') | KeyCode::Up | KeyCode::Down | KeyCode::Home
                            | KeyCode::End | KeyCode::Char(' ') | KeyCode::Enter
                    ) {
                        app.changelog_ensure_visible = true;
                    }
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.show_changelog = false,
                        KeyCode::Char('j') | KeyCode::Down => {
                            if whats_new {
                                app.changelog_scroll = app.changelog_scroll.saturating_add(1);
                            } else {
                                app.changelog_selected = (app.changelog_selected + 1).min(last);
                            }
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            if whats_new {
                                app.changelog_scroll = app.changelog_scroll.saturating_sub(1);
                            } else {
                                app.changelog_selected = app.changelog_selected.saturating_sub(1);
                            }
                        }
                        KeyCode::PageDown => {
                            app.changelog_scroll = app.changelog_scroll.saturating_add(10);
                        }
                        KeyCode::PageUp => {
                            app.changelog_scroll = app.changelog_scroll.saturating_sub(10);
                        }
                        KeyCode::Char('g') | KeyCode::Home => {
                            if whats_new {
                                app.changelog_scroll = 0;
                            } else {
                                app.changelog_selected = 0;
                            }
                        }
                        KeyCode::Char('G') | KeyCode::End => {
                            if whats_new {
                                app.changelog_scroll = usize::MAX;
                            } else {
                                app.changelog_selected = last;
                            }
                        }
                        KeyCode::Char(' ') | KeyCode::Enter if !whats_new => {
                            if let Some(release) = releases.get(app.changelog_selected) {
                                let version = release.version.to_string();
                                app.toggle_changelog_release(&version);
                            }
                        }
                        KeyCode::Char('m') => app.changelog_maximized = !app.changelog_maximized,
                        _ => {}
                    }
                    continue;
                }

                // Header dropdown (`[cols ▾]` / `[sort ▾]`): each item's mnemonic letter picks it,
                // arrows move a selection, space/enter activate it (columns stay open, sort closes),
                // esc/q close. Ctrl-C still quits.
                if app.dropdown.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.close_dropdown(),
                        KeyCode::Down => app.dropdown_move(1),
                        KeyCode::Up => app.dropdown_move(-1),
                        KeyCode::Char(' ') | KeyCode::Enter => {
                            if let Some(index) = app.dropdown.and_then(|dropdown| dropdown.selected) {
                                if app.dropdown_activate(index) {
                                    app.close_dropdown();
                                }
                            }
                        }
                        // Columns-dropdown footer buttons: `*` select/deselect-all, `0` reset.
                        KeyCode::Char('*')
                            if app.dropdown.is_some_and(|dropdown| dropdown.kind.is_columns()) =>
                        {
                            app.dropdown_run_action(app::DropdownColAction::ToggleAll);
                        }
                        KeyCode::Char('0')
                            if app.dropdown.is_some_and(|dropdown| dropdown.kind.is_columns()) =>
                        {
                            app.dropdown_run_action(app::DropdownColAction::Reset);
                        }
                        // A mnemonic letter picks its item directly (no modifiers).
                        KeyCode::Char(ch)
                            if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            if app.dropdown_activate_key(ch) {
                                app.close_dropdown();
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Settings modal (`,`): j/k move, space/enter toggle, esc/q/, close. Works over
                // both the main list and the repo page since it's gated before either.
                if app.show_settings {
                    // Any keyboard command re-snaps the view to the selected setting on the next
                    // render (the wheel, handled in the mouse branch, deliberately does not — it
                    // scrolls the container freely). Mirrors a web app: scroll with the wheel, then
                    // a key press jumps back to the focused control.
                    app.settings_ensure_visible = true;
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    // `R` (or the footer `R reset` chip) resets all settings to defaults via a
                    // confirmation — handled before search so the chip works even while typing.
                    if let KeyCode::Char('R') = key.code {
                        if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
                            app.open_settings_reset_confirm();
                            continue;
                        }
                    }
                    // Search input focused: typing edits the query; Enter/Down jumps to the results;
                    // Esc clears + unfocuses; everything else is captured as text.
                    if app.settings_search_focused {
                        match key.code {
                            KeyCode::Esc => app.settings_clear_search(),
                            KeyCode::Enter | KeyCode::Down | KeyCode::Up => {
                                app.settings_search_focused = false;
                            }
                            KeyCode::Backspace => app.settings_search_backspace(),
                            KeyCode::Char(ch)
                                if !key.modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT,
                                ) =>
                            {
                                app.settings_search_push(ch);
                            }
                            _ => {}
                        }
                        continue;
                    }
                    match key.code {
                        // `/` focuses the search box (filters rows across all tabs).
                        KeyCode::Char('/') => app.settings_begin_search(),
                        KeyCode::Esc => {
                            if app.settings_search.is_empty() {
                                app.show_settings = false;
                            } else {
                                app.settings_clear_search();
                            }
                        }
                        KeyCode::Char('q') | KeyCode::Char(',') => {
                            app.show_settings = false;
                        }
                        // Shift+↑/↓ switch the tab (alongside Tab / Shift+Tab); plain ↑/↓ (j/k)
                        // move the row.
                        KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            app.settings_cycle_tab(true);
                        }
                        KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            app.settings_cycle_tab(false);
                        }
                        KeyCode::Char('j') | KeyCode::Down => app.settings_move(1),
                        KeyCode::Char('k') | KeyCode::Up => app.settings_move(-1),
                        // Tab / Shift+Tab switch the tab (in every layout).
                        KeyCode::Tab => app.settings_cycle_tab(true),
                        KeyCode::BackTab => app.settings_cycle_tab(false),
                        // ←/→: accordion collapses/expands the selected section; tabbed + flat cycle
                        // the selected setting's value.
                        KeyCode::Right => {
                            if app.settings_layout == crate::app::SettingsLayout::Accordion {
                                app.set_selected_settings_section(false);
                            } else {
                                app.cycle_selected_setting(true);
                            }
                        }
                        KeyCode::Left => {
                            if app.settings_layout == crate::app::SettingsLayout::Accordion {
                                app.set_selected_settings_section(true);
                            } else {
                                app.cycle_selected_setting(false);
                            }
                        }
                        KeyCode::Char(' ') | KeyCode::Enter => {
                            // In accordion mode, enter/space on a header expands/collapses it; on a
                            // row it toggles the setting. Other layouts always toggle the row.
                            if app.settings_layout == crate::app::SettingsLayout::Accordion
                                && app.settings_on_header.is_some()
                            {
                                app.toggle_focused_accordion_section();
                            } else {
                                app.toggle_selected_setting();
                            }
                        }
                        // `v` cycles the tabbed → accordion → flat layout (hint in the bottom border).
                        KeyCode::Char('v') => {
                            app.settings_layout = app.settings_layout.cycle();
                            app.settings_tab =
                                AppState::settings_tab_of_row(app.settings_selected);
                            // Entering accordion focuses the current row's section header; leaving
                            // clears the header focus (other layouts select rows).
                            app.settings_on_header =
                                (app.settings_layout == crate::app::SettingsLayout::Accordion)
                                    .then(|| AppState::settings_tab_of_row(app.settings_selected));
                            app.settings_scroll = 0;
                            app.save_state();
                        }
                        _ => {}
                    }
                    continue;
                }

                // Copy menu (`y` on the repo page): pick path / branch / both, then copy.
                // Branch-checkout picker: type to filter, ↑↓ to move, Enter checks out (with a
                // dirty-tree confirmation), Esc closes. Typed chars edit the filter, so nav is arrows.
                if app.branch_picker.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    match key.code {
                        KeyCode::Esc => app.close_branch_picker(),
                        KeyCode::Down => app.branch_picker_move(1),
                        KeyCode::Up => app.branch_picker_move(-1),
                        KeyCode::Backspace => {
                            if let Some(picker) = app.branch_picker.as_mut() {
                                picker.filter.pop();
                                picker.selected = 0;
                            }
                        }
                        KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if let Some(picker) = app.branch_picker.as_mut() {
                                picker.filter.push(ch);
                                picker.selected = 0;
                            }
                        }
                        KeyCode::Enter => {
                            let chosen = app.branch_picker.as_ref().and_then(|picker| {
                                let filtered = picker.filtered();
                                let idx = picker.selected.min(filtered.len().saturating_sub(1));
                                filtered.get(idx).map(|name| (picker.repo_idx, name.to_string()))
                            });
                            if let Some((repo_idx, branch)) = chosen {
                                let dirty = app.repos[repo_idx]
                                    .lock()
                                    .unwrap()
                                    .details
                                    .as_ref()
                                    .map(|info| info.dirty_count)
                                    .unwrap_or(0);
                                app.close_branch_picker();
                                if dirty > 0 {
                                    app.confirm = Some(app::ConfirmDialog::simple(
                                        format!(
                                            "Working tree has {dirty} uncommitted change(s). Switch to '{branch}'? Non-conflicting changes carry over; git refuses if any would be overwritten."
                                        ),
                                        app::ConfirmAction::CheckoutBranch { repo_idx, branch },
                                        true,
                                    ));
                                } else {
                                    drop(app);
                                    tokio::spawn(run_checkout(
                                        Arc::clone(&app_state),
                                        repo_idx,
                                        branch,
                                        false,
                                    ));
                                    continue;
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Coverage panel: when the filter is focused (`/`), typed chars edit the query;
                // otherwise Tab/Shift-Tab switch owner tabs, ↑↓/jk move, space toggles a row's
                // checkbox, a/A select/clear all, f toggles forks, x toggles archived, r refreshes,
                // Esc/q closes. (The clone action is wired in a later step.)
                if app.coverage_modal.is_some() && app.dropdown.is_none() {
                    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    if app.coverage_modal.as_ref().is_some_and(|state| state.owner_input.is_some())
                    {
                        match key.code {
                            KeyCode::Esc => app.coverage_owner_cancel(),
                            KeyCode::Enter => {
                                if app.coverage_owner_commit() {
                                    pending_coverage = true;
                                }
                            }
                            KeyCode::Backspace => app.coverage_owner_pop(),
                            KeyCode::Char(ch)
                                if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                app.coverage_owner_push(ch)
                            }
                            _ => {}
                        }
                        continue;
                    }
                    let filter_focused =
                        app.coverage_modal.as_ref().is_some_and(|state| state.filter_focused);
                    if filter_focused {
                        match key.code {
                            KeyCode::Esc | KeyCode::Enter => {
                                if let Some(state) = app.coverage_modal.as_mut() {
                                    state.filter_focused = false;
                                }
                            }
                            KeyCode::Backspace => app.coverage_filter_pop(),
                            KeyCode::Char(ch)
                                if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                app.coverage_filter_push(ch)
                            }
                            _ => {}
                        }
                        continue;
                    }
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.close_coverage(),
                        KeyCode::Tab => app.coverage_cycle_tab(true),
                        KeyCode::BackTab => app.coverage_cycle_tab(false),
                        KeyCode::Down | KeyCode::Char('j') => app.coverage_move(1),
                        KeyCode::Up | KeyCode::Char('k') => app.coverage_move(-1),
                        KeyCode::Char('/') => {
                            if let Some(state) = app.coverage_modal.as_mut() {
                                state.filter_focused = true;
                            }
                        }
                        KeyCode::Char('+') => app.coverage_owner_prompt(),
                        KeyCode::Char('s') => {
                            let (col, row) = app.coverage_axis_anchor();
                            app.open_dropdown(app::DropdownKind::CoverageAxis, col, row);
                        }
                        KeyCode::Char('S') => app.coverage_toggle_siblings(),
                        KeyCode::Char(' ') => app.coverage_toggle_check(),
                        KeyCode::Char('a') => app.coverage_set_all(true),
                        KeyCode::Char('A') => app.coverage_set_all(false),
                        KeyCode::Char('f') | KeyCode::Char('F') => app.coverage_toggle_forks(),
                        KeyCode::Char('x') | KeyCode::Char('X') => app.coverage_toggle_archived(),
                        KeyCode::Char('r') | KeyCode::Char('R') => {
                            app.coverage_refresh();
                            pending_coverage = true;
                        }
                        KeyCode::Char('c') | KeyCode::Char('C') => {
                            let busy =
                                app.coverage_modal.as_ref().is_some_and(|state| state.cloning);
                            let count = app
                                .coverage_modal
                                .as_ref()
                                .map(|state| state.checked_missing().len())
                                .unwrap_or(0);
                            if busy {
                                app.show_toast("Clone already in progress");
                            } else if count == 0 {
                                app.show_toast("No missing repos selected — press space to select");
                            } else {
                                pending_coverage_clone = true;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Branch-filter modal: Tab/Shift-Tab cycles active/local/remote/any, ↑↓ move, Enter
                // applies (row 0 clears, when present). Typed chars edit the live query, so nav is
                // arrows (matching the branch-picker's same typed-filter-vs-arrow-nav rule).
                if app.branch_filter_modal.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    match key.code {
                        KeyCode::Esc => app.close_branch_filter(),
                        KeyCode::Tab => app.branch_filter_cycle_mode(true),
                        KeyCode::BackTab => app.branch_filter_cycle_mode(false),
                        KeyCode::Down => app.branch_filter_move(1),
                        KeyCode::Up => app.branch_filter_move(-1),
                        KeyCode::Backspace => {
                            if let Some(modal) = app.branch_filter_modal.as_mut() {
                                modal.query.pop();
                                modal.selected = 0;
                            }
                        }
                        KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if let Some(modal) = app.branch_filter_modal.as_mut() {
                                modal.query.push(ch);
                                modal.selected = 0;
                            }
                        }
                        KeyCode::Enter => app.branch_filter_apply_selected(),
                        _ => {}
                    }
                    continue;
                }

                if app.kebab.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('.') => app.close_kebab(),
                        KeyCode::Char('j') | KeyCode::Down => app.kebab_move(1),
                        KeyCode::Char('k') | KeyCode::Up => app.kebab_move(-1),
                        KeyCode::Char(' ') | KeyCode::Enter => {
                            if let Some(repo_idx) = kebab_activate(
                                &mut app,
                                &mut retry_queue,
                                &mut pending_claude,
                                &mut pending_lazygit,
                                &mut pending_coverage,
                            ) {
                                drop(app);
                                tokio::spawn(run_load_branches(Arc::clone(&app_state), repo_idx));
                                continue;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                if app.copy_menu.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('y') => {
                            app.copy_menu = None;
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            let next = app.copy_menu.unwrap_or(0) + 1;
                            if next < AppState::COPY_MENU_ROWS {
                                app.copy_menu = Some(next);
                            }
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            app.copy_menu = Some(app.copy_menu.unwrap_or(0).saturating_sub(1));
                        }
                        KeyCode::Char(' ') | KeyCode::Enter => {
                            let text =
                                app.repo_page_target().map(|row| app.copy_menu_text(&row));
                            app.copy_menu = None;
                            if let Some(text) = text {
                                app.show_copy_toast(&text);
                                drop(app);
                                copy_to_clipboard(&text);
                                continue;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Base-branch picker (`b` on the repo page): choose a base / auto-detect, then
                // recompute that branch's stats against it.
                // Folder picker (`A`): type to filter, ↑↓ move, Enter open-folder/select-repo,
                // ←/Backspace parent, ^S select the current folder, ^B bookmark, ^H home, Esc cancel.
                if app.picker.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    let outcome = app.picker.as_mut().unwrap().on_key(key);
                    match outcome {
                        tuilith::find::browse::Outcome::Open => {}
                        tuilith::find::browse::Outcome::Cancelled => {
                            app.sync_picker_bookmarks();
                            app.picker = None;
                        }
                        tuilith::find::browse::Outcome::Picked(path) => {
                            app.sync_picker_bookmarks();
                            app.picker = None;
                            if let Some(abs) = app.add_root(path) {
                                let throttle = app.throttle.clone();
                                let max_jobs = app.max_jobs;
                                let depth = app.discovery_max_depth;
                                let timeout = app.discovery_timeout_secs;
                                let icons = app.icon_style;
                                let no_wt = app.discovery_no_worktrees;
                                drop(app);
                                tokio::spawn(run_discovery(
                                    Arc::clone(&app_state),
                                    vec![abs],
                                    depth,
                                    throttle,
                                    max_jobs,
                                    timeout,
                                    icons,
                                    no_wt,
                                    false,
                                ));
                                continue;
                            }
                        }
                    }
                    continue;
                }

                // Fuzzy finder overlay (`P`): type to filter, ↑↓/PgUp/PgDn to move, ^S to cycle
                // sort, Enter to jump the list to that repo (records the visit), Esc to close.
                if app.finder.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    // Take the finder out so it closes unless it stays open.
                    let mut finder = app.finder.take().unwrap();
                    match finder.on_key(key) {
                        tuilith::find::Outcome::Cancelled => {}
                        tuilith::find::Outcome::Picked(item) => app.finder_jump(&item.key()),
                        tuilith::find::Outcome::Open => app.finder = Some(finder),
                    }
                    continue;
                }

                if app.base_picker.is_some() {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.base_picker = None,
                        KeyCode::Char('j') | KeyCode::Down => app.move_base_picker(1),
                        KeyCode::Char('k') | KeyCode::Up => app.move_base_picker(-1),
                        KeyCode::Char('g') | KeyCode::Home => app.move_base_picker(isize::MIN),
                        KeyCode::Char('G') | KeyCode::End => app.move_base_picker(isize::MAX),
                        KeyCode::Char(' ') | KeyCode::Enter => {
                            if let Some((repo_index, _)) = app.confirm_base_picker() {
                                let repo = Arc::clone(&app.repos[repo_index]);
                                drop(app);
                                tokio::spawn(run_branch_stats(repo));
                                continue;
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Diff modal: scroll, toggle the dirty-diff mode, or close. Skipped while help is
                // open so the help overlay (gated below) handles keys instead.
                // PR viewer modal: scroll with j/k/g/G/PgUp/PgDn, `/` searches, `o` opens it in the
                // browser, esc/q closes. Captured before the other views so it owns input while open.
                if app.pr_modal.is_some() && !app.show_help {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    // While the search box is focused, keystrokes edit the query (not scroll/toggle).
                    let search_focused =
                        app.pr_modal.as_ref().is_some_and(|modal| modal.search_focused);
                    if search_focused {
                        if let Some(modal) = app.pr_modal.as_mut() {
                            match key.code {
                                KeyCode::Esc => {
                                    modal.search.clear();
                                    modal.search_focused = false;
                                }
                                KeyCode::Enter => modal.search_focused = false,
                                KeyCode::Backspace => {
                                    modal.search.pop();
                                }
                                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                                    modal.search.push(ch);
                                }
                                _ => {}
                            }
                        }
                        continue;
                    }
                    let scroll_by = |app: &mut AppState, set: Option<usize>, delta: isize| {
                        if let Some(modal) = app.pr_modal.as_mut() {
                            modal.scroll = match set {
                                Some(value) => value,
                                None if delta < 0 => modal.scroll.saturating_sub((-delta) as usize),
                                None => modal.scroll.saturating_add(delta as usize),
                            };
                        }
                    };
                    let pr_tab = app.pr_modal.as_ref().map(|modal| modal.tab);
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.pr_modal = None,
                        // Tab bar: Tab/Shift+Tab cycle, 1..5 jump to a tab directly.
                        KeyCode::Tab => app.pr_modal_cycle_tab(true),
                        KeyCode::BackTab => app.pr_modal_cycle_tab(false),
                        KeyCode::Char(digit @ '1'..='5') => {
                            let idx = digit as usize - '1' as usize;
                            app.pr_modal_select_tab(app::PrModalTab::ALL[idx]);
                        }
                        // `d` cycles the Files tab's render style (raw → unified → split).
                        KeyCode::Char('d') if pr_tab == Some(app::PrModalTab::Files) => {
                            if let Some(modal) = app.pr_modal.as_mut() {
                                modal.files_view = modal.files_view.cycle();
                                modal.scroll = 0;
                            }
                        }
                        // Search only applies on the text tabs (Description / Conversation).
                        KeyCode::Char('/') if pr_tab.is_some_and(|tab| tab.is_text()) => {
                            if let Some(modal) = app.pr_modal.as_mut() {
                                modal.search_focused = true;
                            }
                        }
                        KeyCode::Char('o') => {
                            if let Some(url) = app.pr_modal.as_ref().map(|modal| modal.url.clone()) {
                                drop(app);
                                open_url(&url);
                                continue;
                            }
                        }
                        // `z` toggles collapse-all (mnemonic shared with the repo-page fold chord).
                        KeyCode::Char('z') => {
                            if let Some(modal) = app.pr_modal.as_mut() {
                                let collapse = !modal.all_collapsed();
                                modal.set_all_collapsed(collapse);
                            }
                        }
                        KeyCode::Char('j') | KeyCode::Down => scroll_by(&mut app, None, 1),
                        KeyCode::Char('k') | KeyCode::Up => scroll_by(&mut app, None, -1),
                        KeyCode::Char('g') | KeyCode::Home => scroll_by(&mut app, Some(0), 0),
                        KeyCode::Char('G') | KeyCode::End => scroll_by(&mut app, Some(usize::MAX), 0),
                        KeyCode::PageDown => scroll_by(&mut app, None, 15),
                        KeyCode::PageUp => scroll_by(&mut app, None, -15),
                        _ => {}
                    }
                    continue;
                }

                if app.diff_modal.is_some() && !app.show_help {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    let page = app.diff_modal_viewport.max(1);
                    let scroll_by = |app: &mut AppState, delta: isize| {
                        if let Some(modal) = app.diff_modal.as_mut() {
                            modal.scroll = if delta < 0 {
                                modal.scroll.saturating_sub((-delta) as usize)
                            } else {
                                modal.scroll.saturating_add(delta as usize)
                            };
                        }
                    };
                    // Re-fetch the selected file's diff after a selection change.
                    let refetch_file = |app_state: &Arc<Mutex<AppState>>| {
                        tokio::spawn(run_diff_modal_file(Arc::clone(app_state)));
                    };
                    let last_file = app
                        .diff_modal
                        .as_ref()
                        .map(|modal| modal.files.len().saturating_sub(1));
                    let focus = app.diff_modal.as_ref().map(|modal| modal.focus).unwrap_or_default();
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.diff_modal = None,
                        // `?` opens help (the overlay shows the diff-modal hotkeys).
                        KeyCode::Char('?') => app.open_help(),
                        // Tab switches which panel j/k/g/G drive (file list ⇄ diff).
                        KeyCode::Tab | KeyCode::BackTab => app.diff_modal_toggle_focus(),
                        // j/k/↑/↓ drive the focused panel: pick a file, or scroll the diff.
                        KeyCode::Char('j') | KeyCode::Down => {
                            if focus == DiffFocus::Files {
                                if app.diff_modal_select(1) {
                                    drop(app);
                                    refetch_file(&app_state);
                                    continue;
                                }
                            } else {
                                scroll_by(&mut app, 1);
                            }
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            if focus == DiffFocus::Files {
                                if app.diff_modal_select(-1) {
                                    drop(app);
                                    refetch_file(&app_state);
                                    continue;
                                }
                            } else {
                                scroll_by(&mut app, -1);
                            }
                        }
                        KeyCode::Char('g') | KeyCode::Home => {
                            if focus == DiffFocus::Files {
                                if app.diff_modal_select_index(0) {
                                    drop(app);
                                    refetch_file(&app_state);
                                    continue;
                                }
                            } else if let Some(modal) = app.diff_modal.as_mut() {
                                modal.scroll = 0;
                            }
                        }
                        KeyCode::Char('G') | KeyCode::End => {
                            if focus == DiffFocus::Files {
                                if let Some(last) = last_file {
                                    if app.diff_modal_select_index(last) {
                                        drop(app);
                                        refetch_file(&app_state);
                                        continue;
                                    }
                                }
                            } else if let Some(modal) = app.diff_modal.as_mut() {
                                modal.scroll = usize::MAX;
                            }
                        }
                        // Shift/Alt+Page pages the file list (selection moves a viewport at a time).
                        KeyCode::PageDown | KeyCode::PageUp
                            if key.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                        {
                            let step = app.diff_files_viewport.max(1) as isize;
                            let delta = if key.code == KeyCode::PageUp { -step } else { step };
                            if app.diff_modal_select(delta) {
                                drop(app);
                                refetch_file(&app_state);
                                continue;
                            }
                        }
                        // Plain Page keys always scroll the diff panel.
                        KeyCode::PageDown => scroll_by(&mut app, isize::try_from(page).unwrap_or(isize::MAX)),
                        KeyCode::PageUp => scroll_by(&mut app, -isize::try_from(page).unwrap_or(isize::MAX)),
                        // `f` cycles the status filter (all → each present status → all).
                        KeyCode::Char('f') => {
                            if app.diff_modal_cycle_filter() {
                                drop(app);
                                refetch_file(&app_state);
                                continue;
                            }
                        }
                        // `t` toggles the dirty-diff mode (uncommitted ⇄ base branch).
                        KeyCode::Char('t') => {
                            if app.diff_modal_toggle_mode() {
                                let app_state_clone = Arc::clone(&app_state);
                                drop(app);
                                tokio::spawn(run_diff_modal(app_state_clone));
                                continue;
                            }
                        }
                        // `v` cycles the diff render style (raw → unified → split).
                        KeyCode::Char('v') => app.diff_modal_cycle_view(),
                        // Clear/delete what the modal is showing: close the modal, then raise the
                        // confirm dialog over the repo page.
                        KeyCode::Char('d') => {
                            let source = app.diff_modal.as_ref().map(|modal| modal.source.clone());
                            match source {
                                // A branch diff is read-only — `d` does nothing (modal stays open).
                                Some(DiffSource::Branch { .. }) | None => {}
                                Some(source) => {
                                    app.diff_modal = None;
                                    if let Some(idx) = app.repo_page {
                                        let repo_path = app.repos[idx].lock().unwrap().path.clone();
                                        match source {
                                            DiffSource::Stash { index, .. } => {
                                                let app_state_clone = Arc::clone(&app_state);
                                                drop(app);
                                                tokio::spawn(run_prepare_drop_stash(app_state_clone, idx, index));
                                                continue;
                                            }
                                            // The checked-out branch: discard its uncommitted changes.
                                            DiffSource::Dirty { path, .. } if path == repo_path => {
                                                let app_state_clone = Arc::clone(&app_state);
                                                drop(app);
                                                tokio::spawn(run_prepare_discard(app_state_clone, idx, path));
                                                continue;
                                            }
                                            DiffSource::Dirty { path, .. } => {
                                                app.confirm = Some(ConfirmDialog::simple(
                                                    format!(
                                                        "Remove worktree {}? Uncommitted changes will be LOST.",
                                                        path.display()
                                                    ),
                                                    ConfirmAction::RemoveWorktree {
                                                        repo_idx: idx,
                                                        path,
                                                        force: true,
                                                    },
                                                    true,
                                                ));
                                            }
                                            // Branches & commits are read-only here — `d` is a no-op.
                                            DiffSource::Branch { .. } | DiffSource::Commit { .. } => {}
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                // Dedicated repo page: navigate branches/worktrees and act on the selected row.
                // Restored, this only takes keys when panel [4] holds focus — otherwise keys drive
                // the list/preview (master-detail). Maximized, it's the only panel, so it always wins.
                if app.repo_page.is_some() && !app.show_help && app.active_pane() == Pane::RepoPage {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    // Apply user keybindings: rewrite a bound chord to its action's canonical key so
                    // the match below runs unchanged; a freed default key is swallowed (no-op).
                    let key = match app.keybindings.resolve(keybindings::Context::RepoPage, &key) {
                        keybindings::Resolution::Rewrite(event) => event,
                        keybindings::Resolution::Swallow => continue,
                        keybindings::Resolution::Passthrough => key,
                    };
                    let len = app.repo_page_selectable_len();
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.close_repo_page(),
                        // `m` maximizes / restores the page (Windows-style window control).
                        KeyCode::Char('m') => app.toggle_maximized(Pane::RepoPage),
                        // `?` opens help (the overlay shows the repo-page hotkeys).
                        KeyCode::Char('?') => app.open_help(),
                        // `,` opens settings (handled by the early gate next iteration).
                        KeyCode::Char(',') => app.open_settings(),
                        // `Ctrl+K` opens the keybindings editor.
                        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            app.open_keybindings()
                        }
                        // `t` / `s` open the columns / sort dropdown (anchored under their chip).
                        KeyCode::Char('t') => {
                            if let Some((row, _, end)) = app.page_cols_click {
                                let kind = app.repo_page_cols_dropdown_kind();
                                app.open_dropdown(kind, end, row);
                            }
                        }
                        KeyCode::Char('s') => {
                            if let Some((row, _, end)) = app.page_sort_click {
                                app.open_dropdown(app::DropdownKind::PageSort, end, row);
                            }
                        }
                        // `i` toggles the info panel.
                        KeyCode::Char('i') => {
                            app.repo_page_info = !app.repo_page_info;
                            app.save_state();
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            if app.repo_page_selected + 1 < len {
                                app.repo_page_selected += 1;
                            }
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            app.repo_page_selected = app.repo_page_selected.saturating_sub(1);
                        }
                        KeyCode::Char('g') | KeyCode::Home => app.repo_page_selected = 0,
                        KeyCode::Char('G') | KeyCode::End => {
                            app.repo_page_selected = len.saturating_sub(1)
                        }
                        // Tab / Shift+Tab switch repo-page tabs (when tabbed).
                        KeyCode::Tab => app.repo_page_cycle_tab(true),
                        KeyCode::BackTab => app.repo_page_cycle_tab(false),
                        // `v` toggles the view: maximized → tabbed ⇄ flat (stacked); restored →
                        // tabbed ⇄ flat via the repo-page-tabs mode.
                        KeyCode::Char('v') => {
                            if app.maximized == Some(Pane::RepoPage) {
                                app.repo_page_maximized_tabbed = !app.repo_page_maximized_tabbed;
                                app.save_state();
                            } else {
                                // Flip the current view via a session override — leaves the persisted
                                // `repo_page_tabs` (e.g. Auto) intact so it isn't clobbered to Off.
                                let now = app.repo_page_tabbed();
                                app.repo_page_tabbed_override = Some(!now);
                            }
                        }
                        // `z` collapses/expands the selected row's section; `Z` expands/collapses all
                        // (the keyboard way back when a collapsed section's rows are hidden).
                        KeyCode::Char('z') => app.toggle_selected_repo_page_section(),
                        KeyCode::Char('Z') => app.toggle_all_repo_page_sections(),
                        KeyCode::PageDown => {
                            app.repo_page_scroll = app.repo_page_scroll.saturating_add(10);
                        }
                        KeyCode::PageUp => {
                            app.repo_page_scroll = app.repo_page_scroll.saturating_sub(10);
                        }
                        // Shift+Enter checks out the selected (clean, non-HEAD) branch.
                        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            if let (Some(idx), Some(row)) = (app.repo_page, app.repo_page_target()) {
                                if row.kind == PageRowKind::Branch && !row.is_head {
                                    let app_state_clone = Arc::clone(&app_state);
                                    drop(app);
                                    tokio::spawn(run_checkout(app_state_clone, idx, row.branch, false));
                                    continue;
                                }
                            }
                        }
                        // Enter (or Space) on a stash or a dirty row opens its diff modal;
                        // Shift+Enter checks a branch out instead (handled above).
                        KeyCode::Enter | KeyCode::Char(' ') => {
                            if let Some(source) = app.diff_source_for_selected() {
                                app.open_diff_modal(source);
                                let app_state_clone = Arc::clone(&app_state);
                                drop(app);
                                tokio::spawn(run_diff_modal(app_state_clone));
                                continue;
                            }
                        }
                        // Clear/delete the selected row (stash drop / worktree remove / branch
                        // delete) after a confirmation dialog whose severity scales with danger.
                        KeyCode::Char('d') => {
                            if let (Some(idx), Some(row)) = (app.repo_page, app.repo_page_target()) {
                                // Stash drop gathers the stash's files for the confirm dialog.
                                if let (PageRowKind::Stash, Some(index)) = (row.kind, row.stash_index) {
                                    let app_state_clone = Arc::clone(&app_state);
                                    drop(app);
                                    tokio::spawn(run_prepare_drop_stash(app_state_clone, idx, index));
                                    continue;
                                }
                                if let Some(dialog) = confirm_for_row(idx, &row) {
                                    app.confirm = Some(dialog);
                                } else if row.kind == PageRowKind::Branch && row.is_head {
                                    if row.dirty {
                                        let app_state_clone = Arc::clone(&app_state);
                                        drop(app);
                                        tokio::spawn(run_prepare_discard(app_state_clone, idx, row.path));
                                        continue;
                                    }
                                    app.repo_page_message =
                                        Some("can't delete the current branch".to_string());
                                }
                            }
                        }
                        // Start claude code in the selected row's path.
                        KeyCode::Char('c') => {
                            if let Some(row) = app.repo_page_target() {
                                pending_claude = Some(row.path);
                            }
                        }
                        // Open lazygit in the selected row's path.
                        KeyCode::Char('l') => {
                            if let Some(row) = app.repo_page_target() {
                                pending_lazygit = Some(row.path);
                            }
                        }
                        // Open the copy menu (pick path / branch / both).
                        KeyCode::Char('y') => {
                            if app.repo_page_target().is_some() {
                                app.copy_menu = Some(0);
                            }
                        }
                        // Open the base-branch picker for the selected branch (override which base
                        // its diff stats compare against; no-op on non-branch rows).
                        KeyCode::Char('b') => {
                            let selection = app.repo_page_selected;
                            app.open_base_picker(selection);
                        }
                        // Open the selected branch on the remote host.
                        KeyCode::Char('o') => {
                            if let (Some(idx), Some(row)) = (app.repo_page, app.repo_page_target()) {
                                let url = app.repos[idx].lock().unwrap().remote_url.clone();
                                if let Some(url) = url {
                                    let branch_url = format!("{url}/tree/{}", row.branch);
                                    drop(app);
                                    open_url(&branch_url);
                                    continue;
                                }
                            }
                        }
                        // Fast-forward the selected branch/worktree.
                        KeyCode::Char('p') => {
                            if let (Some(idx), Some(row)) = (app.repo_page, app.repo_page_target()) {
                                let app_state_clone = Arc::clone(&app_state);
                                drop(app);
                                tokio::spawn(run_pull_branch(app_state_clone, idx, row));
                                continue;
                            }
                        }
                        // Fast-forward every fast-forwardable local branch in the repo.
                        KeyCode::Char('P') => {
                            if let Some(idx) = app.repo_page {
                                let loaded = {
                                    let state = app.repos[idx].lock().unwrap();
                                    state.page.is_some() && !state.page_loading
                                };
                                if loaded {
                                    let app_state_clone = Arc::clone(&app_state);
                                    drop(app);
                                    tokio::spawn(run_pull_all_branches(app_state_clone, idx));
                                    continue;
                                }
                            }
                        }
                        // Switch a merged/gone-upstream branch to its suggested base and pull (S).
                        KeyCode::Char('S') => {
                            if let Some(idx) = app.repo_page {
                                let top =
                                    app.repos[idx].lock().unwrap().switch_targets().into_iter().next();
                                match top {
                                    Some(base) => app.pending_switch.push((idx, base)),
                                    None => app.show_toast(
                                        "nothing to switch to — the branch's upstream isn't gone",
                                    ),
                                }
                            }
                        }
                        // `1`/`2`/`3`/`4` jump to a pane (so the repo page isn't a focus trap). When a
                        // pane is maximized, this swaps which pane is maximized; otherwise it moves
                        // focus. Unavailable targets are a no-op. (Shared with the main-view handler.)
                        KeyCode::Char(digit @ ('1' | '2' | '3' | '4')) => {
                            app.focus_or_maximize_pane(pane_for_digit(digit));
                        }
                        _ => {}
                    }
                    continue;
                }

                // Help modal: swallow keys while open (scroll or close).
                if app.show_help {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        drop(app);
                        return Ok(130);
                    }
                    // `/` search applies to every tab. While active, printable chars edit the query
                    // (Esc clears, Backspace deletes); arrows/Tab fall through to scroll/switch.
                    if app.help_filter.is_some() {
                        match key.code {
                            KeyCode::Esc => {
                                app.help_filter = None;
                                continue;
                            }
                            KeyCode::Backspace => {
                                if let Some(query) = app.help_filter.as_mut() {
                                    query.pop();
                                }
                                continue;
                            }
                            KeyCode::Char(ch)
                                if !key.modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT,
                                ) =>
                            {
                                if let Some(query) = app.help_filter.as_mut() {
                                    query.push(ch);
                                }
                                app.help_scroll = 0;
                                continue;
                            }
                            _ => {}
                        }
                    } else if key.code == KeyCode::Char('/') {
                        app.help_filter = Some(String::new());
                        app.help_scroll = 0;
                        continue;
                    }
                    // Interactive CLI builder (CLI & Flags tab) intercepts its own keys — but not
                    // while a search is active (then typing edits the query, handled above).
                    if app.help_tab == app::HelpTab::CliFlags && app.help_filter.is_none() {
                        if app.cli_builder.editing.is_some() {
                            let idx = app.cli_builder.selected;
                            match key.code {
                                // Esc / Enter just leave edit mode — the value is already applied.
                                KeyCode::Esc | KeyCode::Enter => app.cli_builder.editing = None,
                                KeyCode::Backspace => {
                                    if let Some(buffer) = app.cli_builder.editing.as_mut() {
                                        buffer.pop();
                                    }
                                }
                                KeyCode::Char(ch)
                                    if !key.modifiers.intersects(
                                        KeyModifiers::CONTROL | KeyModifiers::ALT,
                                    ) =>
                                {
                                    if let Some(buffer) = app.cli_builder.editing.as_mut() {
                                        buffer.push(ch);
                                    }
                                }
                                _ => {}
                            }
                            // Auto-apply live: the command updates as you type; a non-empty value
                            // checks the flag on so it's included.
                            if let Some(buffer) = app.cli_builder.editing.clone() {
                                let value = buffer.trim().to_string();
                                let non_empty = !value.is_empty();
                                app.cli_builder.values[idx] = value;
                                if non_empty {
                                    app.cli_builder.set_on(idx, true);
                                }
                            }
                            continue;
                        }
                        let idx = app.cli_builder.selected;
                        match key.code {
                            KeyCode::Down | KeyCode::Char('j') => {
                                let last = app::CLI_FLAGS.len().saturating_sub(1);
                                app.cli_builder.selected = (idx + 1).min(last);
                                continue;
                            }
                            KeyCode::Up | KeyCode::Char('k') => {
                                app.cli_builder.selected = idx.saturating_sub(1);
                                continue;
                            }
                            // Space toggles the checkbox (cascades to children when unchecked).
                            KeyCode::Char(' ') => {
                                app.cli_builder.toggle(idx);
                                continue;
                            }
                            // Enter edits a value/positional flag; on a toggle it flips the checkbox.
                            KeyCode::Enter => {
                                if app.cli_builder.enabled(idx) {
                                    match app::CLI_FLAGS[idx].kind {
                                        app::CliFlagKind::Toggle => app.cli_builder.toggle(idx),
                                        _ => {
                                            app.cli_builder.editing =
                                                Some(app.cli_builder.values[idx].clone());
                                        }
                                    }
                                }
                                continue;
                            }
                            // `f` swaps the selected flag's short/long form.
                            KeyCode::Char('f') => {
                                app.cli_builder.toggle_short(idx);
                                continue;
                            }
                            KeyCode::Char('y') => {
                                let command = app.cli_builder.command();
                                app.show_toast("command copied");
                                drop(app);
                                copy_to_clipboard(&command);
                                continue;
                            }
                            // `h` cycles the help-display mode (always / on hover / never).
                            KeyCode::Char('h') => {
                                app.cli_builder.help_mode = app.cli_builder.help_mode.cycle();
                                app.save_state();
                                continue;
                            }
                            _ => {}
                        }
                    }
                    match key.code {
                        KeyCode::Char('?') | KeyCode::Esc | KeyCode::Char('q') => {
                            app.show_help = false;
                        }
                        // Tab / Shift+Tab cycle help tabs; the choice is persisted so it reopens here.
                        KeyCode::Tab => {
                            app.help_filter = None;
                            let next = app.help_tab.next();
                            app.set_help_tab(next);
                            app.help_scroll = 0;
                            app.save_state();
                        }
                        KeyCode::BackTab => {
                            app.help_filter = None;
                            let prev = app.help_tab.prev();
                            app.set_help_tab(prev);
                            app.help_scroll = 0;
                            app.save_state();
                        }
                        // `K` pops the interactive keyboard viewer (same as clicking [K ⌨ keyboard]).
                        KeyCode::Char('K') => {
                            app.show_keyboard = true;
                            app.keyboard_selected = None;
                            app.keyboard_scroll = 0;
                        }
                        // `m` maximizes/restores the modal (same as clicking the button).
                        KeyCode::Char('m') => app.help_maximized = !app.help_maximized,
                        // Design System tab: `v` cycles flat/tabbed; in tabbed, `[`/`]` move sections.
                        KeyCode::Char('v') if app.help_tab == app::HelpTab::DesignSystem => {
                            app.design_layout = app.design_layout.cycle();
                            app.help_scroll = 0;
                            app.save_state();
                        }
                        KeyCode::Char(']')
                            if app.help_tab == app::HelpTab::DesignSystem
                                && app.design_layout == app::DesignLayout::Tabbed =>
                        {
                            app.design_section = (app.design_section + 1) % app::DESIGN_SECTIONS.len();
                            app.help_scroll = 0;
                        }
                        KeyCode::Char('[')
                            if app.help_tab == app::HelpTab::DesignSystem
                                && app.design_layout == app::DesignLayout::Tabbed =>
                        {
                            app.design_section =
                                (app.design_section + app::DESIGN_SECTIONS.len() - 1) % app::DESIGN_SECTIONS.len();
                            app.help_scroll = 0;
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            app.help_scroll = app.help_scroll.saturating_add(1);
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            app.help_scroll = app.help_scroll.saturating_sub(1);
                        }
                        KeyCode::PageDown => {
                            app.help_scroll = app.help_scroll.saturating_add(10);
                        }
                        KeyCode::PageUp => {
                            app.help_scroll = app.help_scroll.saturating_sub(10);
                        }
                        KeyCode::Char('g') | KeyCode::Home => app.help_scroll = 0,
                        KeyCode::Char('G') | KeyCode::End => app.help_scroll = usize::MAX,
                        KeyCode::Char('D') => {
                            drop(app);
                            open_url(render::DOCS_URL);
                            continue;
                        }
                        _ => {}
                    }
                    continue;
                }

                // `v` view mode: pick grouped (`g`) or tree (`t`), then exit. Esc/any other
                // key just closes the menu.
                if app.pending_leader == Some(Leader::View) {
                    match key.code {
                        KeyCode::Char('g') => app.toggle_grouping_view(),
                        KeyCode::Char('t') => app.toggle_tree_view(),
                        _ => {}
                    }
                    app.pending_leader = None;
                    continue;
                }

                // `z` fold mode (vim-style): za toggle · zo/zc open/close selected ·
                // zO expand subtree · zM collapse all · zR expand all. Esc/other closes.
                if app.pending_leader == Some(Leader::Fold) {
                    match key.code {
                        KeyCode::Char('a') => {
                            app.toggle_selected_header();
                        }
                        KeyCode::Char('o') => app.nav_right(),
                        KeyCode::Char('c') => app.nav_left(),
                        KeyCode::Char('O') => app.expand_subtree(),
                        KeyCode::Char('M') => app.collapse_all(),
                        KeyCode::Char('R') => app.expand_all(),
                        _ => {}
                    }
                    app.pending_leader = None;
                    continue;
                }

                // Apply user keybindings: rewrite a bound chord to its action's canonical key so the
                // match below runs unchanged; a freed default key is swallowed (no-op). Esc/q/Ctrl-C
                // (and the new-build Ctrl-R/Ctrl-X gate above) aren't remappable, so they pass through.
                let key = match app.keybindings.resolve(keybindings::Context::List, &key) {
                    keybindings::Resolution::Rewrite(event) => event,
                    keybindings::Resolution::Swallow => continue,
                    keybindings::Resolution::Passthrough => key,
                };

                // Normal key handling
                match (key.code, key.modifiers) {
                    // Quit — but if a restored panel [4] is open while another pane holds focus,
                    // Esc/q backs out of the panel first (rather than surprising the user with a quit).
                    (KeyCode::Char('q'), _) | (KeyCode::Esc, _) => {
                        if app.repo_page.is_some() {
                            app.close_repo_page();
                        } else {
                            let all_done = app.all_done;
                            drop(app);
                            if all_done {
                                return Ok(compute_exit_code(&app_state));
                            } else {
                                return Ok(2); // user quit mid-run
                            }
                        }
                    }
                    (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                        drop(app);
                        return Ok(130);
                    }
                    // `Ctrl+K` opens the keybindings editor (remap shortcuts). Before the nav arms,
                    // whose `(Char('k'), _)` would otherwise swallow it.
                    (KeyCode::Char('k'), KeyModifiers::CONTROL) => app.open_keybindings(),
                    // `Ctrl+E` opens the file explorer for the selected repo.
                    (KeyCode::Char('e'), KeyModifiers::CONTROL) => app.open_explorer_selected(),
                    // `C` opens the org-coverage panel (which repos in each GitHub org aren't cloned).
                    (KeyCode::Char('C'), _) => {
                        let roots = app.root_dirs.clone();
                        let depth = app.discovery_max_depth;
                        app.open_coverage(roots, depth);
                        pending_coverage = true;
                    }

                    // Navigation
                    (KeyCode::Char('j'), _) | (KeyCode::Down, _) => {
                        app.nav_down();
                    }
                    (KeyCode::Char('k'), _) | (KeyCode::Up, _) => {
                        app.nav_up();
                    }
                    // Tree-style group navigation: ← jumps to the group header / collapses,
                    // → expands a collapsed group.
                    (KeyCode::Left, _) => {
                        app.nav_left();
                    }
                    (KeyCode::Right, _) => {
                        app.nav_right();
                    }
                    (KeyCode::Char('g'), _) => {
                        app.nav_top();
                    }
                    (KeyCode::Char('G'), _) => {
                        app.nav_bottom();
                    }

                    // Tab / Shift+Tab: cycle focus across the visible panels.
                    (KeyCode::Tab, _) => app.cycle_focus(true),
                    (KeyCode::BackTab, _) => app.cycle_focus(false),
                    // `1`-`4`: focus the list / info / result / repo-page panel directly (lazygit-style).
                    // Jump to a pane; when one is maximized this swaps which pane is maximized.
                    (KeyCode::Char(digit @ ('1' | '2' | '3' | '4')), _) => {
                        app.focus_or_maximize_pane(pane_for_digit(digit));
                    }

                    // Space: collapse/expand a selected group header, else toggle the Result
                    // preview overlay (temporary switch).
                    (KeyCode::Char(' '), _) => {
                        if !app.toggle_selected_header() {
                            app.result_overlay = !app.result_overlay;
                        }
                    }

                    // `v` leader: arm the view-mode chord (`g` grouped · `t` tree).
                    (KeyCode::Char('v'), _) => {
                        app.pending_leader = Some(Leader::View);
                    }
                    // `z` leader: arm the fold chord (za/zo/zc/zO/zM/zR).
                    (KeyCode::Char('z'), _) => {
                        app.pending_leader = Some(Leader::Fold);
                    }
                    // Direct fold keys: `-` collapse all · `+`/`=` expand all · `*` expand subtree.
                    (KeyCode::Char('-'), _) => app.collapse_all(),
                    (KeyCode::Char('+'), _) | (KeyCode::Char('='), _) => app.expand_all(),
                    (KeyCode::Char('*'), _) => app.expand_subtree(),
                    // `Z`: re-resolve dynamic (command/url) group memberships now.
                    (KeyCode::Char('Z'), _) => {
                        if app.any_dynamic_groups() {
                            for group in &mut app.groups {
                                if group.source.is_dynamic() {
                                    group.resolving = true;
                                }
                            }
                            drop(app);
                            tokio::spawn(groups::run_group_resolution(
                                Arc::clone(&app_state),
                                true,
                            ));
                        } else if !app.groups.is_empty() {
                            app.show_toast("no dynamic groups to refresh");
                        }
                    }

                    // Help modal
                    (KeyCode::Char('?'), _) => app.open_help(),

                    // `t` / `s` open the columns / sort dropdown, anchored under their header chip
                    // (the same menu a click opens; per-item mnemonics pick from the keyboard).
                    (KeyCode::Char('t'), _) => {
                        if let Some((row, _, end)) = app.list_cols_click {
                            app.open_dropdown(app::DropdownKind::ListColumns, end, row);
                        }
                    }
                    (KeyCode::Char('s'), _) => {
                        if let Some((row, _, end)) = app.list_sort_click {
                            app.open_dropdown(app::DropdownKind::ListSort, end, row);
                        }
                    }

                    // `Ctrl+F` opens/reconfigures the branch-existence filter modal.
                    (KeyCode::Char('f'), KeyModifiers::CONTROL) => app.open_branch_filter(),
                    // `f` opens the status-filter dropdown, anchored under its filter-bar chip (or
                    // the "+ add filter" button when the status filter isn't active yet).
                    (KeyCode::Char('f'), _) => {
                        let anchor = app
                            .filter_chip_click
                            .iter()
                            .find(|(_, _, _, kind)| *kind == app::FilterKind::Status)
                            .map(|&(row, _, end, _)| (end, row))
                            .or_else(|| app.filter_add_click.map(|(row, _, end)| (end, row)));
                        if let Some(anchor) = anchor {
                            app.open_filter_kind(app::FilterKind::Status, anchor);
                        }
                    }
                    // `F` clears every active filter chip at once (search text is separate — Esc
                    // while typing, or the inline `×`, clears that).
                    (KeyCode::Char('F'), _) => app.reset_all_filters(),

                    // `,` opens the settings modal.
                    (KeyCode::Char(','), _) => app.open_settings(),

                    // Resize the split: [ narrows the left pane, ] widens it.
                    (KeyCode::Char('['), _) => {
                        app.adjust_split(-0.03);
                    }
                    (KeyCode::Char(']'), _) => {
                        app.adjust_split(0.03);
                    }

                    // Filter
                    (KeyCode::Char('/'), _) => app.begin_filter_input(),

                    // `m` maximizes / restores the focused pane (every pane; consistent with the
                    // repo page). Favorite moved to `b` (★), favorites-first to `B`.
                    (KeyCode::Char('m'), _) => {
                        let pane = app.active_pane();
                        app.toggle_maximized(pane);
                    }
                    (KeyCode::Char('b'), _) => app.toggle_selected_favorite(),
                    (KeyCode::Char('B'), _) => app.toggle_favorites_first(),

                    // `.` opens the kebab (⋮) menu for the selected repo (state-aware actions).
                    (KeyCode::Char('.'), _) => {
                        if let Some(idx) = app.selected_repo_index() {
                            app.open_kebab(idx);
                        }
                    }

                    // `Ctrl+P` opens the fuzzy finder overlay (jump to any repo across all folders).
                    (KeyCode::Char('p'), KeyModifiers::CONTROL) => app.open_finder(),
                    // `p` opens the selected repo's PR in polygit's PR viewer (when one is detected);
                    // `P` opens it on GitHub (existing PR, else compare-vs-base). Both defer to the
                    // shared consumer below (same as the footer-chip clicks), so there's one path.
                    (KeyCode::Char('p'), _) => {
                        if let Some(idx) = app.selected_repo_index() {
                            pending_pr_view = Some(idx);
                        }
                    }
                    (KeyCode::Char('P'), _) => {
                        if let Some(idx) = app.selected_repo_index() {
                            pending_pr_web = Some(idx);
                        }
                    }

                    // Open the folder picker to add a folder/repo to the workspace.
                    (KeyCode::Char('A'), _) => app.open_picker(),

                    // Remove the selected repo's (or folder header's) root from the workspace
                    // (`X` or Delete — Delete isn't reliably delivered by every terminal).
                    (KeyCode::Delete, _) | (KeyCode::Char('X'), _) => app.remove_selected_root(),

                    // Preview scroll (when preview focused)
                    (KeyCode::PageUp, _) if app.focus == Pane::Result => {
                        if let Some(repo_idx) = app.selected_repo_index() {
                            let mut state = app.repos[repo_idx].lock().unwrap();
                            state.auto_scroll = false;
                            state.preview_scroll =
                                state.preview_scroll.saturating_sub(20);
                        }
                    }
                    (KeyCode::PageDown, _) if app.focus == Pane::Result => {
                        if let Some(repo_idx) = app.selected_repo_index() {
                            let total = {
                                let state = app.repos[repo_idx].lock().unwrap();
                                state.log.lines().len()
                            };
                            let mut state = app.repos[repo_idx].lock().unwrap();
                            state.preview_scroll =
                                (state.preview_scroll + 20).min(total.saturating_sub(1));
                        }
                    }
                    (KeyCode::End, _) if app.focus == Pane::Result => {
                        if let Some(repo_idx) = app.selected_repo_index() {
                            let mut state = app.repos[repo_idx].lock().unwrap();
                            state.auto_scroll = true;
                        }
                    }

                    // List navigation: jump and page (when the preview isn't focused).
                    (KeyCode::Home, _) => app.nav_top(),
                    (KeyCode::End, _) => app.nav_bottom(),
                    (KeyCode::PageUp, _) => {
                        let step = (app.list_area.height.saturating_sub(2)) as usize;
                        app.nav_page_up(step);
                    }
                    (KeyCode::PageDown, _) => {
                        let step = (app.list_area.height.saturating_sub(2)) as usize;
                        app.nav_page_down(step);
                    }

                    // Clear log buffer for selected repo
                    (KeyCode::Char('x'), _) => {
                        if let Some(repo_idx) = app.selected_repo_index() {
                            let mut state = app.repos[repo_idx].lock().unwrap();
                            state.log.clear();
                        }
                    }

                    // Toggle the info block above the log/diff (tracks the selection).
                    (KeyCode::Char('i'), _) => {
                        app.info_pinned = !app.info_pinned;
                    }
                    // Toggle the result/log panel (bottom of the preview); hidden, info fills it.
                    (KeyCode::Char('I'), _) => app.toggle_result_panel(),
                    // Cycle the info panel's grouping layout (titled → spaced → flat).
                    (KeyCode::Char('L'), _) => app.cycle_info_layout(),
                    // Open the documentation website in the browser (`D` cycles the result
                    // category tab instead, so this moved to Ctrl+D — still mnemonic).
                    (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                        drop(app);
                        open_url(render::DOCS_URL);
                    }
                    // Cycle the Diff category's sub-display: log → raw → unified → split → log.
                    (KeyCode::Char('d'), _) => {
                        app.cycle_result_diff_view();
                    }
                    // Cycle the Result pane's category tab: diff / tags / branches / commits /
                    // files, skipping any tab with nothing to show.
                    (KeyCode::Char('D'), _) => {
                        app.cycle_result_category();
                    }
                    // Open the selected repo's remote in the browser.
                    (KeyCode::Char('o'), _) => {
                        let url = app
                            .selected_repo_index()
                            .and_then(|idx| app.repos[idx].lock().unwrap().remote_url.clone());
                        if let Some(url) = url {
                            drop(app);
                            open_url(&url);
                        }
                    }
                    // Copy the selected repo's local path to the clipboard.
                    (KeyCode::Char('y'), _) => {
                        if let Some(idx) = app.selected_repo_index() {
                            let path = app.repos[idx].lock().unwrap().path.display().to_string();
                            app.show_copy_toast(&path);
                            drop(app);
                            copy_to_clipboard(&path);
                        }
                    }
                    // Copy the selected repo's remote URL to the clipboard.
                    (KeyCode::Char('Y'), _) => {
                        let url = app
                            .selected_repo_index()
                            .and_then(|idx| app.repos[idx].lock().unwrap().remote_url.clone());
                        if let Some(url) = url {
                            app.show_copy_toast(&url);
                            drop(app);
                            copy_to_clipboard(&url);
                        }
                    }
                    // Start claude code in the selected repo (suspends the TUI; handled below).
                    (KeyCode::Char('c'), _) => {
                        if let Some(idx) = app.selected_repo_index() {
                            pending_claude = Some(app.repos[idx].lock().unwrap().path.clone());
                        }
                    }
                    // Open lazygit in the selected repo (suspends the TUI like `c`).
                    (KeyCode::Char('l'), _) => {
                        if let Some(idx) = app.selected_repo_index() {
                            pending_lazygit = Some(app.repos[idx].lock().unwrap().path.clone());
                        }
                    }
                    // Switch a merged/gone-upstream branch to its suggested base and pull (S).
                    (KeyCode::Char('S'), _) => {
                        if let Some(idx) = app.selected_repo_index() {
                            let top =
                                app.repos[idx].lock().unwrap().switch_targets().into_iter().next();
                            match top {
                                Some(base) => app.pending_switch.push((idx, base)),
                                None => app.show_toast("nothing to switch to — the branch's upstream isn't gone"),
                            }
                        }
                    }

                    // Enter / double-click: collapse/expand a selected group header, else open
                    // the dedicated repo page for the selected repo.
                    (KeyCode::Enter, _) => {
                        if !app.toggle_selected_header() {
                            app.open_repo_page();
                        }
                    }

                    // Retry selected repo if it has an issue (failed or skipped).
                    (KeyCode::Char('r'), _) => {
                        if let Some(repo_idx) = app.selected_repo_index() {
                            let retryable = {
                                let state = app.repos[repo_idx].lock().unwrap();
                                state.status.is_retryable()
                            };
                            if retryable {
                                drop(app);
                                retry_queue.push(repo_idx);
                            }
                        }
                    }
                    // Retry all repos with an issue (failed or skipped).
                    (KeyCode::Char('R'), _) => {
                        let retryable = app.retryable_repos();
                        drop(app);
                        retry_queue.extend(retryable);
                    }
                    // Refetch selected repo: re-run regardless of status, unless it's in progress.
                    (KeyCode::Char('e'), _) => {
                        if let Some(repo_idx) = app.selected_repo_index() {
                            let refetchable = {
                                let state = app.repos[repo_idx].lock().unwrap();
                                state.status.is_terminal()
                            };
                            if refetchable {
                                drop(app);
                                retry_queue.push(repo_idx);
                            }
                        }
                    }
                    // Refetch all repos not currently in progress.
                    (KeyCode::Char('E'), _) => {
                        let refetchable = app.refetchable_repos();
                        drop(app);
                        retry_queue.extend(refetchable);
                    }
                    // `u`/`U`: refresh local git facts (branch, ahead/behind, dirty, …) for the
                    // selected repo / all repos WITHOUT pulling. Cheap, network-free.
                    (KeyCode::Char('u'), _) => {
                        if let Some(repo_idx) = app.selected_repo_index() {
                            let repo = Arc::clone(&app.repos[repo_idx]);
                            drop(app);
                            tokio::spawn(run_repo_details(repo));
                        }
                    }
                    (KeyCode::Char('U'), _) => {
                        let repos = app.repos.clone();
                        let max_jobs = app.max_jobs;
                        drop(app);
                        tokio::spawn(run_all_details(repos, max_jobs, true));
                    }

                    _ => {}
                }
            }
            _ => {}
            }
        }

        // Lazily load the repo page (fetch + branches + worktrees) when it's open.
        {
            let mut app = app_state.lock().unwrap();
            if let Some(idx) = app.repo_page {
                let repo = Arc::clone(&app.repos[idx]);
                {
                    let mut state = repo.lock().unwrap();
                    if state.page.is_none() && !state.page_loading {
                        state.page_loading = true;
                        drop(state);
                        // Seed this repo's per-branch overrides from the persisted map so the stats
                        // worker resolves each base correctly on first paint.
                        app.seed_repo_base_overrides(idx);
                        tokio::spawn(run_repo_page(Arc::clone(&repo)));
                    } else if state.page.is_some() {
                        drop(state);
                        // Rows exist now — snap the selection to the current branch (once).
                        app.focus_head_branch_if_pending();
                    }
                }
                // The repo page's info panel shows the PR too — resolve it (cache-aware).
                if let Some(pr_repo) = app.maybe_resolve_pr(idx, now_unix()) {
                    tokio::spawn(run_pull_request(pr_repo, now_unix()));
                }
            }
        }

        // Once a git-backed column is enabled, fetch details for all repos in the background.
        {
            let mut app = app_state.lock().unwrap();
            if app.columns.any_git() && !app.details_pass_spawned {
                app.details_pass_spawned = true;
                let repos = app.repos.clone();
                let max_jobs = app.max_jobs;
                drop(app);
                tokio::spawn(run_all_details(repos, max_jobs, false));
            }
        }

        // While the branch-existence filter is armed (the modal is open, or a filter is applied),
        // fetch bulk branch data for any repo that doesn't have it yet. Re-triggerable (unlike the
        // one-shot `details_pass_spawned` above) — a repo count change re-fires it, so repos that
        // stream in via append-only discovery after the filter armed still get backfilled.
        {
            let mut app = app_state.lock().unwrap();
            let armed = app.branch_filter_modal.is_some() || app.branch_filter.is_some();
            if armed && app.repos.len() != app.branch_filter_fetched_count {
                app.branch_filter_fetched_count = app.repos.len();
                let repos = app.repos.clone();
                let max_jobs = app.max_jobs;
                drop(app);
                tokio::spawn(run_all_branches(repos, max_jobs, false));
            }
        }

        // When the PR column is enabled, resolve PRs for all repos in the background — bounded and
        // cache-aware (fresh entries are skipped, so a warm cache never re-hits `gh`). Network, so
        // capped low to stay gentle on the GitHub API.
        {
            let mut app = app_state.lock().unwrap();
            if app.columns.pull_request && !app.pr_pass_spawned {
                app.pr_pass_spawned = true;
                let repos = app.repos.clone();
                let max_jobs = app.max_jobs.min(8);
                let cache = app.pr_cache.clone();
                drop(app);
                tokio::spawn(run_all_prs(repos, max_jobs, now_unix(), cache));
            }
        }

        // Lazily fetch details/diff for the selected repo when those views are open.
        {
            let app = app_state.lock().unwrap();
            // The info block (`i`) needs details, regardless of the log/diff view beneath it.
            if app.info_pinned {
                if let Some(idx) = app.selected_repo_index() {
                    let repo = Arc::clone(&app.repos[idx]);
                    {
                        let mut state = repo.lock().unwrap();
                        // Fetch when never loaded, or re-fetch when a pull marked details stale so
                        // the panel reflects the new HEAD (sha, ahead/behind, last commit).
                        if (state.details.is_none() || state.details_stale) && !state.details_loading
                        {
                            state.details_loading = true;
                            drop(state);
                            tokio::spawn(run_repo_details(Arc::clone(&repo)));
                        }
                    }
                    // Resolve the open PR for the info panel, honoring the 5-min cache TTL (seeds
                    // from a fresh entry; only hits `gh` when stale/missing).
                    if let Some(pr_repo) = app.maybe_resolve_pr(idx, now_unix()) {
                        tokio::spawn(run_pull_request(pr_repo, now_unix()));
                    }
                }
            }
            if app.right_view == RightView::Diff && app.pane_diff_view != ResultDiffView::Log {
                if let Some(idx) = app.selected_repo_index() {
                    let repo = Arc::clone(&app.repos[idx]);
                    let mut state = repo.lock().unwrap();
                    if state.diff.is_none() {
                        state.diff = Some(vec!["(loading…)".to_string()]);
                        drop(state);
                        tokio::spawn(run_repo_diff(repo));
                    }
                }
            }
            // Lazily load the Commits/Files tabs' data from the last pull's sha range, once per pull.
            if matches!(app.right_view, RightView::Commits | RightView::Files) {
                if let Some(idx) = app.selected_repo_index() {
                    let repo = Arc::clone(&app.repos[idx]);
                    let mut state = repo.lock().unwrap();
                    if state.pulled_commits.is_none() && !state.pulled_details_loading {
                        state.pulled_details_loading = true;
                        drop(state);
                        tokio::spawn(run_pulled_details(repo));
                    }
                }
            }
        }

        // Lazily fetch the PR modal's Files-tab diff (`gh pr diff`) the first time that tab is shown.
        {
            let mut app = app_state.lock().unwrap();
            let want = app.pr_modal.as_ref().is_some_and(|modal| {
                modal.tab == app::PrModalTab::Files
                    && modal.view.is_some()
                    && modal.files_diff.is_none()
                    && !modal.files_diff_loading
            });
            if want {
                if let Some(modal) = app.pr_modal.as_mut() {
                    modal.files_diff_loading = true;
                }
                drop(app);
                tokio::spawn(run_pr_diff(Arc::clone(&app_state)));
            }
        }

        tick = tick.wrapping_add(1);
    }
}

fn compute_exit_code(app_state: &Arc<Mutex<AppState>>) -> i32 {
    let app = app_state.lock().unwrap();
    let has_failed = app
        .repos
        .iter()
        .any(|repo| repo.lock().unwrap().status.is_failed());
    if has_failed {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn help_lists_every_subcommand() {
        let listed: Vec<&str> = crate::commands::HELP_SECTIONS
            .iter()
            .flat_map(|(_, rows)| rows.iter())
            .flat_map(|(primary, aliases, _)| {
                std::iter::once(*primary)
                    .chain(aliases.split(',').map(str::trim).filter(|alias| !alias.is_empty()))
            })
            .collect();
        for command in super::Cli::command().get_subcommands() {
            let name = command.get_name();
            if name == "help" {
                continue;
            }
            assert!(
                listed.contains(&name),
                "`{name}` is missing from HELP_SECTIONS, so `polygit --help` never mentions it"
            );
        }
    }

    use super::wheel_step;
    use crossterm::event::KeyModifiers;

    #[test]
    fn wheel_step_scales_with_modifiers() {
        // No modifier → base step.
        assert_eq!(wheel_step(KeyModifiers::NONE, 1, 30), 1);
        assert_eq!(wheel_step(KeyModifiers::NONE, 3, 30), 3);
        // Shift → 5× base.
        assert_eq!(wheel_step(KeyModifiers::SHIFT, 1, 30), 5);
        assert_eq!(wheel_step(KeyModifiers::SHIFT, 3, 30), 15);
        // Ctrl / Alt → a full page.
        assert_eq!(wheel_step(KeyModifiers::CONTROL, 3, 30), 30);
        assert_eq!(wheel_step(KeyModifiers::ALT, 1, 30), 30);
        // Page never collapses to zero.
        assert_eq!(wheel_step(KeyModifiers::CONTROL, 3, 0), 1);
    }

    #[test]
    fn hint_key_ctrl_preserves_control_modifier() {
        let ev = super::hint_key_event(crate::app::HintKey::Ctrl('s'));
        assert_eq!(ev.code, crossterm::event::KeyCode::Char('s'));
        assert_eq!(ev.modifiers, KeyModifiers::CONTROL);
        let plain = super::hint_key_event(crate::app::HintKey::Char('s'));
        assert_eq!(plain.modifiers, KeyModifiers::NONE);
    }

    #[test]
    fn burst_drainable_allows_keys_and_wheel_but_holds_clicks_for_render() {
        use crossterm::event::{Event, KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
        let key = Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        let wheel = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
        let moved = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 2,
            row: 2,
            modifiers: KeyModifiers::NONE,
        });
        let click = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 2,
            modifiers: KeyModifiers::NONE,
        });
        assert!(super::is_burst_drainable(&key));
        assert!(super::is_burst_drainable(&wheel));
        assert!(super::is_burst_drainable(&moved));
        assert!(!super::is_burst_drainable(&click));
    }
}
