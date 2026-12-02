use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::io::Read;
use std::io::Write;
use std::ops::DerefMut;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::RwLock;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use arboard::Clipboard;
use crossterm::event;
use crossterm::event::Event;
use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;
use crossterm::event::MouseButton;
use crossterm::event::MouseEvent;
use crossterm::event::MouseEventKind;
use git2::Repository;

use crate::cli;
use crate::cmd_log::CmdLog;
use crate::cmd_log::CmdLogEntry;
use crate::config::Config;
use crate::error::Error;
use crate::file_watcher::FileWatcher;
use crate::item_data::Rev;
use crate::items::RenderParams;
use crate::menu::Menu;
use crate::menu::PendingMenu;
use crate::ops::Op;
use crate::picker::PickerData;
use crate::picker::PickerState;
use crate::picker::{Picked, PickerStatus};
use crate::prompt;
use crate::rebase_todo::RebaseTodo;
use crate::screen;
use crate::screen::Screen;
use crate::screen::pager::Paged;
use crate::term::{Busy, Term};
use crate::text_input;
use crate::ui;

use super::Res;

/// The spinner saying what the action running is busy with (see [`Term::busy`]), and what it says,
/// so that it can be started again.
struct Busying {
    spinner: Busy,
    what: String,
    style: crate::style::Style,
}

pub(crate) struct State {
    pub repo: Option<Rc<Repository>>,
    /// Project root directory when opened without a git repository (or from `--root`).
    pub workspace_root: Option<std::path::PathBuf>,
    pub config: Arc<Config>,
    pub pending_keys: Vec<(KeyModifiers, KeyCode)>,
    pub quit: bool,
    /// What gitu exits with. Non-zero only to tell git, which is waiting on
    /// gitu as its sequence editor, to call the rebase off: it is until the
    /// list is accepted.
    pub exit_code: i32,
    pub screens: Vec<Screen>,
    pub pending_menu: Option<PendingMenu>,
    pending_cmd: Option<PendingCmd>,
    /// The spinner saying what the action running is busy with, which a question it asks stops
    /// until it is answered.
    busy: Option<Busying>,
    enable_async_cmds: bool,
    pub debug: bool,
    pub current_cmd_log: CmdLog,
    pub prompt: prompt::Prompt,
    pub picker: Option<PickerState>,
    /// The commit `select_commit` named, read by [`App::pick_commit`].
    pub picked_commit: Option<String>,
    /// The numbers of the merged or closed PRs the user has said they want to comment on anyway.
    /// Never written to disk: delta asks again each time it runs.
    pub commenting_on_finished_prs: HashSet<u64>,
    /// The numbers of the merged or closed PRs whose state a message has said while delta runs.
    pub told_finished_prs: HashSet<u64>,
    /// Renderer features chosen in-session, overlaying the user's own
    /// configuration. Never written to disk: quitting returns them to it.
    pub features: Rc<[String]>,
    /// The theme overlaid after `features`, as configured and as chosen since.
    pub theme: Option<String>,
    /// How much of a file to ask git for around each change (`-U8`, `-W`),
    /// chosen in-session. `None` is git's own default.
    pub context: Option<Rc<str>>,
    /// The keys that toggle renderer features, as configured and as set since.
    pub feature_keys: BTreeMap<String, char>,
    /// The features `config` was resolved with, as `features` and `theme` overlay them.
    config_features: Rc<[String]>,
    pub clipboard: Option<Clipboard>,
    /// Whether ops that write are hidden and refused, and nothing chosen
    /// in-session is saved ([`crate::config::ReadOnly`]).
    pub read_only: bool,
    needs_redraw: bool,
    /// The terminal's width as last seen, and since when it has been that width. Rows are
    /// rendered again at a new width once it has held for [`RESIZE_RENDER_DELAY`], so that
    /// dragging a window's edge runs the renderer once.
    pub(crate) terminal_width: Option<(u16, Instant)>,
    file_watcher: Option<FileWatcher>,
    inhibit_close_menu: bool,
    pub github: Arc<dyn crate::pr::github::GitHub>,
    /// GitHub being asked for a PR on screen (see [`App::ask_github`]).
    asking_github: Option<crate::ops::pr::AskingGitHub>,
}

pub struct App {
    pub(crate) state: State,
}

impl State {
    /// The git repository, or an error when running outside a git repository (e.g. `delta tui <file>`).
    pub(crate) fn repo(&self) -> Res<Rc<Repository>> {
        self.repo
            .clone()
            .ok_or_else(|| Error::LocalPr("This action requires a git repository".to_owned()))
    }

    /// Directory to resolve git/delta config from.
    pub(crate) fn config_dir(&self) -> std::path::PathBuf {
        if let Some(repo) = &self.repo {
            return repo.workdir().unwrap_or(repo.path()).to_path_buf();
        }
        if let Some(root) = &self.workspace_root {
            return root.clone();
        }
        std::env::current_dir().unwrap_or_default()
    }

    /// Project root directory for workspace threads.
    pub(crate) fn workspace_root(&self) -> Res<std::path::PathBuf> {
        if let Some(root) = &self.workspace_root {
            return Ok(root.clone());
        }
        let repo = self.repo()?;
        repo.workdir()
            .map(std::path::Path::to_path_buf)
            .ok_or(Error::NoRepoWorkdir)
    }

    /// Whether changes are shown as difftastic sees them: whether the delta feature named
    /// difftastic is enabled, in-session or by the user's own configuration.
    pub(crate) fn difftastic(&self) -> bool {
        let enabled = crate::ops::editor::enabled_by_config(self);
        crate::ops::editor::is_enabled(self, crate::ops::editor::DIFFTASTIC, &enabled)
    }

    /// Whether newly added markdown files in diffs are rendered with `markdown_renderer.command`:
    /// whether the delta feature named `markdown` is enabled, in-session or by the user's own
    /// configuration.
    pub(crate) fn markdown(&self) -> bool {
        let enabled = crate::ops::editor::enabled_by_config(self);
        crate::ops::editor::is_enabled(self, crate::ops::editor::MARKDOWN, &enabled)
    }
}

impl App {
    pub fn create(
        repo: Option<Rc<Repository>>,
        size: (u16, u16),
        args: &cli::Args,
        config: Arc<Config>,
        enable_async_cmds: bool,
        piped: Option<Paged>,
    ) -> Res<Self> {
        let (workspace_root, file_target) = if args.command.is_none()
            && piped.is_none()
            && let Some(ref file) = args.file
        {
            let (root, disk_path, display_path) =
                resolve_file_target(repo.as_deref(), args.root.as_deref(), file)?;
            (Some(root), Some((disk_path, display_path)))
        } else {
            (
                repo.as_deref()
                    .and_then(Repository::workdir)
                    .map(std::path::Path::to_path_buf),
                None,
            )
        };
        let config_dir = repo
            .as_deref()
            .map(|r| r.workdir().unwrap_or(r.path()).to_path_buf())
            .or_else(|| workspace_root.clone())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let enabled_features = config
            .general
            .diff_renderer
            .enabled_features
            .get(&config_dir);
        let params = RenderParams {
            size,
            features: overlay(&[], config.general.diff_renderer.theme.as_deref()),
            context: None,
            difftastic: enabled_features
                .iter()
                .any(|feature| feature == crate::ops::editor::DIFFTASTIC),
            difftastic_all: false,
            markdown: enabled_features
                .iter()
                .any(|feature| feature == crate::ops::editor::MARKDOWN),
            streaming: enable_async_cmds,
            config: Arc::clone(&config),
        };
        let github: Arc<dyn crate::pr::github::GitHub> = Arc::new(crate::pr::github::Gh {
            workdir: config_dir.clone(),
        });

        let require_repo = || {
            repo.clone()
                .ok_or_else(|| Error::LocalPr("This command requires a git repository".to_owned()))
        };

        let screens = match args.command {
            // A patch piped to gitu: git's output is already in hand, with the command it ran.
            _ if let Some(paged) = piped => {
                vec![screen::pager::create(
                    Arc::clone(&config),
                    require_repo()?,
                    params,
                    paged,
                )?]
            }
            None if let Some((disk_path, display_path)) = file_target => {
                let root = workspace_root
                    .clone()
                    .expect("file_target sets workspace_root");
                vec![crate::ops::pr::file_screen(
                    Arc::clone(&config),
                    repo.clone(),
                    root,
                    params,
                    disk_path,
                    display_path,
                    None,
                )?]
            }
            Some(cli::Commands::Show { ref reference }) => {
                vec![screen::pager::show(
                    Arc::clone(&config),
                    require_repo()?,
                    params.clone(),
                    reference,
                )?]
            }
            Some(cli::Commands::Blame { ref rev, ref file }) => {
                vec![screen::blame::create(
                    Arc::clone(&config),
                    require_repo()?,
                    params.clone(),
                    file.clone(),
                    rev.clone(),
                    None,
                )?]
            }
            Some(cli::Commands::Rebase { ref upstream }) => {
                let repo = require_repo()?;
                let todo = RebaseTodo::capture(&repo, OsStr::new(upstream), &[])?;
                vec![rebase_todo_screen(&config, &repo, params.clone(), todo)?]
            }
            Some(cli::Commands::SequenceEditor { ref file }) => {
                let repo = require_repo()?;
                let todo = RebaseTodo::read(&repo, file)?;
                vec![rebase_todo_screen(&config, &repo, params.clone(), todo)?]
            }
            Some(cli::Commands::Threads { .. } | cli::Commands::Review { .. }) => {
                unreachable!("gitu::run runs threads/pr commands without the TUI")
            }
            None => vec![screen::status::create(
                Arc::clone(&config),
                require_repo()?,
                params,
            )?],
        };

        let clipboard = Clipboard::new()
            .inspect_err(|e| log::warn!("Couldn't initialize clipboard: {e}"))
            .ok();
        let read_only = repo
            .as_deref()
            .is_some_and(|r| config.general.read_only.is_on(r));
        let history_dir = repo
            .as_deref()
            .map(|r| r.path().join("delta"))
            .unwrap_or_else(crate::pr::workspace::threads_dir);
        let prompt = prompt::Prompt::with_history(history_dir, read_only);

        let mut app = Self {
            state: State {
                repo,
                workspace_root,
                feature_keys: config.general.diff_renderer.feature_keys.clone(),
                theme: config.general.diff_renderer.theme.clone(),
                config,
                pending_keys: vec![],
                enable_async_cmds,
                debug: args.debug,
                quit: false,
                exit_code: match args.command {
                    Some(cli::Commands::SequenceEditor { .. }) => 1,
                    _ => 0,
                },
                screens,
                pending_cmd: None,
                busy: None,
                pending_menu: None,
                current_cmd_log: CmdLog::new(),
                prompt,
                picker: None,
                picked_commit: None,
                commenting_on_finished_prs: HashSet::new(),
                told_finished_prs: HashSet::new(),
                features: Rc::from([]),
                config_features: Rc::from([]),
                context: None,
                clipboard,
                read_only,
                file_watcher: None,
                needs_redraw: true,
                terminal_width: None,
                inhibit_close_menu: false,
                github,
                asking_github: None,
            },
        };

        // The menu a screen imposes is in force from the first key on, not from
        // the first key that closes a menu.
        app.close_menu();
        if !app.state.config.binding_errors.is_empty() {
            let msg = format!(
                "Fix these key bindings in git config or gitu's config file:\n{}",
                app.state.config.binding_errors.join("\n")
            );
            app.display_error(msg);
        }
        app.state.file_watcher = app.init_file_watcher()?;
        Ok(app)
    }

    fn init_file_watcher(&mut self) -> Res<Option<FileWatcher>> {
        if !self.state.config.general.refresh_on_file_change.enabled {
            return Ok(None);
        }

        let Some(repo) = &self.state.repo else {
            if let Some(root) = &self.state.workspace_root
                && let Some(file) = self.screen().file.as_deref()
            {
                let disk_path = root.join(file);
                let store_path = crate::pr::workspace::store_path_for_root(root);
                return Ok(FileWatcher::for_file(&disk_path, &store_path)
                    .inspect_err(|err| {
                        self.display_error(err.to_string());
                        self.display_info("File watcher disabled");
                    })
                    .ok());
            }
            return Ok(None);
        };
        let hiding_untracked_files = !repo
            .config()
            .map_err(Error::ReadGitConfig)?
            .get_bool("status.showUntrackedFiles")
            .unwrap_or(true);

        if hiding_untracked_files {
            self.display_info("File watcher disabled (status.showUntrackedFiles is off)");

            return Ok(None);
        }

        Ok(FileWatcher::new(repo)
            .inspect_err(|err| {
                self.display_error(err.to_string());
                self.display_info("File watcher disabled");
            })
            .ok())
    }

    pub fn run(&mut self, term: &mut Term, max_tick_delay: Duration) -> Res<()> {
        while !self.state.quit {
            let event = if term.poll_event(self.poll_timeout(max_tick_delay, Instant::now()))? {
                Some(term.read_event()?)
            } else if term.hung_up() {
                return Ok(());
            } else {
                None
            };

            self.update(term, event)?;
        }

        Ok(())
    }

    pub fn update(&mut self, term: &mut Term, event: Option<Event>) -> Res<()> {
        let is_tick = event.is_none();
        if let Some(e) = event {
            self.handle_event(term, e)?;
        }

        self.rerender_at_terminal_width(term)?;

        let watcher_errors = self
            .state
            .file_watcher
            .as_ref()
            .map(FileWatcher::take_errors)
            .unwrap_or_default();
        for error in watcher_errors {
            self.display_error(error);
        }
        if let Some(file_watcher) = &mut self.state.file_watcher
            && file_watcher.pending_updates()
        {
            let busy = term.busy(
                &Op::Refresh.doing(),
                crate::style::Style::from(&self.state.config.style.info_msg),
            );
            self.reread_review_threads()?;
            self.update_screens()?;
            if busy.finish() {
                self.stage_redraw();
            }
        }

        let finished = self.finish_screens();
        self.handle_result(finished)?;

        let handle_pending_cmd_result = self.handle_pending_cmd(term);
        self.handle_result(handle_pending_cmd_result)?;

        let answered = self.take_github_answer(false);
        self.handle_result(answered)?;

        // Its spinner turns.
        if self.state.pending_cmd.is_some() {
            self.stage_redraw();
        }

        // A thread an agent is working on pulses: its PR is drawn again on each tick, until none
        // is. Skip during input events so scrolling does not redecorate the whole PR on every key.
        if is_tick
            && self
                .screen()
                .threads
                .as_ref()
                .is_some_and(|t| t.pulsing.get())
        {
            self.screen_mut().redecorate();
            self.stage_redraw();
        }

        if self.state.needs_redraw {
            self.redraw_now(term)?;
        }

        Ok(())
    }

    /// Give each screen whose rows were still being drawn all of them, once
    /// they are.
    fn finish_screens(&mut self) -> Res<()> {
        let mut finished = false;
        for screen in &mut self.state.screens {
            finished |= screen.finish()?;
        }
        if finished {
            self.stage_redraw();
        }
        Ok(())
    }

    /// How long the event loop waits for an event before it updates anyway: its tick, or less if
    /// a render at the terminal's new width is due sooner.
    pub(crate) fn poll_timeout(&self, max_tick_delay: Duration, now: Instant) -> Duration {
        match self.resize_render_due() {
            Some(due) => max_tick_delay.min(due.saturating_duration_since(now)),
            None => max_tick_delay,
        }
    }

    /// When the screens are due to be rendered again at the terminal's width, if any screen's rows
    /// were rendered at another: once that width has held for [`RESIZE_RENDER_DELAY`]. Tests,
    /// which have no async commands, render as soon as no event is waiting.
    fn resize_render_due(&self) -> Option<Instant> {
        let (width, since) = self.state.terminal_width?;
        let stale = self
            .state
            .screens
            .iter()
            .any(|screen| screen.rendered_width != width);
        let delay = if self.state.enable_async_cmds {
            RESIZE_RENDER_DELAY
        } else {
            Duration::ZERO
        };
        stale.then_some(since + delay)
    }

    /// Render every screen again when the terminal's width is no longer the one its rows were
    /// rendered at, once that width has held for [`RESIZE_RENDER_DELAY`] and no event is waiting.
    /// The width is the terminal's own, not a resize's, which during a fast drag lags behind it.
    fn rerender_at_terminal_width(&mut self, term: &mut Term) -> Res<()> {
        let width = term.size().map_err(Error::Term)?.0;
        let now = Instant::now();
        if self
            .state
            .terminal_width
            .is_none_or(|(seen, _)| seen != width)
        {
            self.state.terminal_width = Some((width, now));
        }
        match self.resize_render_due() {
            Some(due) if now >= due && !term.has_pending_event()? => {}
            _ => return Ok(()),
        }

        for screen in &mut self.state.screens {
            let height = screen.size.1;
            screen.resize(width, height)?;
        }
        self.rerender_screens()
    }

    /// Read each PR screen's review threads from the local store again, as an
    /// agent may have written to it. This reads no more than the store: unlike
    /// `g r`, it neither fetches from GitHub nor reads Viewed.
    fn reread_review_threads(&mut self) -> Res<()> {
        for screen in &self.state.screens {
            if let Some(threads) = &screen.threads {
                if threads.backend.as_workspace().is_some() {
                    threads.reread_threads()?;
                } else if threads.backend.as_local().is_some() {
                    threads.repin()?;
                } else {
                    return Err(Error::LocalPr(
                        "Couldn't read review threads: the PR on screen is not a local PR"
                            .to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn update_screens(&mut self) -> Res<()> {
        self.rebuild_screens(Screen::refresh)
    }

    /// Rebuild every screen, leaving each cursor where it was in the diff rather
    /// than on the line number it happened to occupy. For a re-render of the
    /// same content (a renderer feature turned on or off), the rows move but the
    /// place in the patch does not.
    pub fn rerender_screens(&mut self) -> Res<()> {
        self.rebuild_screens(Screen::refresh_keeping_position)
    }

    /// [`App::rerender_screens`] for the screen in view only, as a preview: the
    /// screens under it keep what they were rendered with.
    pub(crate) fn rerender_screen(&mut self) -> Res<()> {
        self.follow_features();
        let features = self.overlay();
        let screen = self.state.screens.last_mut().unwrap();
        screen.features = features;
        screen.refresh_keeping_position()?;
        self.stage_redraw();
        Ok(())
    }

    /// The features to render with: those chosen in-session, then the theme.
    fn overlay(&self) -> Rc<[String]> {
        overlay(&self.state.features, self.state.theme.as_deref())
    }

    /// Resolve the config again when the features in force are no longer those it was resolved
    /// with, since a feature in delta's config can hold the TUI's settings.
    fn follow_features(&mut self) {
        if *self.overlay() == *self.state.config_features {
            return;
        }
        self.reload_config();
    }

    /// Resolve the config again from git config with the features currently in force. A config
    /// that fails to resolve is reported, and the one in force kept. The feature keys become the
    /// new config's: in read-only mode, where keys set in-session are not saved, they are lost.
    pub(crate) fn reload_config(&mut self) {
        if !self.state.config.general.diff_renderer.options.is_set() {
            return;
        }
        let features = self.overlay();
        self.state.config_features = Rc::clone(&features);
        let dir = self.state.config_dir();
        let overlay = crate::diff_renderer::feature_overlay(&features);
        match self.state.config.resolved(&dir, overlay.as_deref()) {
            Ok(config) => {
                let config = Arc::new(config);
                self.state.feature_keys = config.general.diff_renderer.feature_keys.clone();
                for screen in &mut self.state.screens {
                    screen.config = Arc::clone(&config);
                }
                self.state.config = config;
            }
            Err(error) => self.display_error(error.to_string()),
        }
    }

    fn rebuild_screens(&mut self, rebuild: impl Fn(&mut Screen) -> Res<()>) -> Res<()> {
        self.follow_features();
        let features = self.overlay();
        let difftastic = self.state.difftastic();
        let markdown = self.state.markdown();
        for screen in &mut self.state.screens {
            screen.features = Rc::clone(&features);
            screen.context = self.state.context.clone();
            screen.difftastic = difftastic;
            screen.markdown = markdown;
            rebuild(screen)?;
        }

        self.stage_redraw();
        Ok(())
    }

    pub fn handle_event(&mut self, term: &mut Term, event: Event) -> Res<()> {
        match event {
            Event::Resize(w, h) => {
                // The rows are fitted to the new size at once; they are rendered again at a new
                // width by `rerender_at_terminal_width`, which reads the terminal's width itself,
                // since a resize's may already be out of date.
                for screen in self.state.screens.iter_mut() {
                    screen.resize(w, h)?;
                }

                self.stage_redraw();
                Ok(())
            }
            Event::Mouse(ref mouse) => {
                if self.state.config.general.mouse_support
                    && self.handle_mouse_input(term, mouse)?
                {
                    self.stage_redraw();
                }
                Ok(())
            }
            Event::Key(mut key) => {
                if self.state.pending_cmd.is_none() {
                    self.state.current_cmd_log.clear();
                }

                if self.state.pending_cmd.is_none() {
                    self.state.current_cmd_log.clear();
                }

                // The key received changes as shift is pressed: '/' becomes '?'
                // on a US keyboard, and tab becomes backtab. The modifier is
                // redundant there, and on the other keys it is the only sign
                // shift was held.
                if matches!(key.code, KeyCode::Char(_) | KeyCode::BackTab) {
                    key.modifiers = key.modifiers.difference(KeyModifiers::SHIFT);
                }

                if self.state.picker.is_some() {
                    self.handle_picker_input(key)?;
                } else if self.state.prompt.state.focused {
                    self.state.prompt.handle_key(key);
                } else if crate::ops::pr::editor_has_focus(self) {
                    let result = crate::ops::pr::handle_editor_key(self, term, key);
                    self.handle_result(result)?;
                } else {
                    self.handle_key_input(term, key)?;
                }

                self.stage_redraw();
                Ok(())
            }
            Event::Paste(text) => {
                if let Some(picker) = self.state.picker.as_mut() {
                    picker.input_state.insert_str(&text);
                    picker.update_filter();
                } else if self.state.prompt.state.focused {
                    self.state.prompt.state.insert_str(&text);
                } else if crate::ops::pr::editor_has_focus(self) {
                    crate::ops::pr::paste_into_editor(self, &text);
                } else {
                    return Ok(());
                }
                self.stage_redraw();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn redraw_now(&mut self, term: &mut Term) -> Res<()> {
        if self.state.screens.last_mut().is_some() {
            ui::ui(term, &mut self.state)?;
            self.state.needs_redraw = false;
        };

        Ok(())
    }

    /// Whether the screen has no items, waiting while it is still being drawn
    /// until either an item arrives or drawing finishes.
    pub fn is_empty(&mut self) -> Res<bool> {
        let screen = self.state.screens.last_mut().unwrap();
        loop {
            if !screen.has_no_items() {
                return Ok(false);
            }
            if !screen.is_drawing() {
                return Ok(true);
            }
            if !screen.finish()? {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Prints the screen, and says so, if it fits on the terminal with a row
    /// to spare for the shell's prompt: less's `--quit-if-one-screen`. Waits
    /// for the rest of a screen still being drawn while what there is fits.
    pub fn print_if_one_screen(&mut self, term: &mut Term) -> Res<bool> {
        let screen = self.state.screens.last_mut().unwrap();
        let (_, rows) = term.size().map_err(Error::Term)?;
        let rows = rows.saturating_sub(1).into();
        loop {
            if !screen.fits_in(rows) {
                return Ok(false);
            }
            if !screen.is_drawing() {
                break;
            }
            if !screen.finish()? {
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        screen::print_screen(term, screen)?;
        Ok(true)
    }

    pub fn stage_redraw(&mut self) {
        self.state.needs_redraw = true;
    }

    fn handle_key_input(&mut self, term: &mut Term, key: event::KeyEvent) -> Res<()> {
        if key.kind != event::KeyEventKind::Press {
            return Ok(());
        }

        let menu = match &self.state.pending_menu {
            None => self.base_menu().unwrap_or(Menu::Root),
            Some(menu) => menu.menu,
        };

        self.state.pending_keys.push((key.modifiers, key.code));

        let bindings = &self.state.config.bindings;
        let mut matching_bindings = bindings
            .match_bindings(&menu, &self.state.pending_keys)
            .collect::<Vec<_>>();
        // The help's own keys come before the top-level keys it lists.
        let menu = if menu == Menu::Help && matching_bindings.is_empty() {
            matching_bindings = bindings
                .match_bindings(&Menu::Root, &self.state.pending_keys)
                .collect();
            Menu::Root
        } else {
            menu
        };

        match matching_bindings[..] {
            [binding] => {
                if binding.keys == self.state.pending_keys {
                    let op = binding.op.clone();
                    self.state.pending_keys.clear();
                    self.handle_op(op, term)?;
                }
            }
            [] => {
                let feature = match self.state.pending_keys[..] {
                    [(KeyModifiers::NONE, KeyCode::Char(key))] if menu == Menu::Root => {
                        self.feature_with_key(key)
                    }
                    _ => None,
                };
                self.state.pending_keys.clear();
                if let Some(name) = feature {
                    if self.state.config.general.commands.contains_key(&name) {
                        crate::ops::command::run(self, term, &name)?;
                    } else if self.state.config.general.views.contains_key(&name) {
                        crate::ops::command::open_view(self, term, &name)?;
                    } else if crate::ops::pr::is_agent_prompt(&self.state.config, &name) {
                        crate::ops::pr::send_named_prompt(self, term, &name)?;
                    } else {
                        crate::ops::editor::toggle_feature(self, &name)?;
                    }
                }
            }
            [_, ..] => (),
        }

        Ok(())
    }

    fn handle_mouse_input(&mut self, term: &mut Term, mouse: &MouseEvent) -> Res<bool> {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let click_y = mouse.row as usize;
                if self.screen().is_valid_screen_line(click_y) {
                    let old_cursor = self.screen().cursor;
                    let clicked_checkbox =
                        self.screen().is_delta_checkbox_click(click_y, mouse.column);
                    self.handle_op(Op::MoveToScreenLine(click_y), term)?;
                    if clicked_checkbox {
                        self.handle_op(Op::ToggleViewed, term)?;
                    } else if old_cursor == self.screen().cursor
                        && self.screen().get_selected_item().data.is_section()
                    {
                        self.handle_op(Op::ToggleSection, term)?;
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                let click_y = mouse.row as usize;
                if self.screen().is_valid_screen_line(click_y) {
                    self.handle_op(Op::MoveToScreenLine(click_y), term)?;
                    self.handle_op(Op::Show, term)?;
                }
            }
            MouseEventKind::ScrollUp => {
                let scroll_lines = self.state.config.general.mouse_scroll_lines;
                if scroll_lines > 0 {
                    self.screen_mut().scroll_view_up(scroll_lines);
                }
            }
            MouseEventKind::ScrollDown => {
                let scroll_lines = self.state.config.general.mouse_scroll_lines;
                if scroll_lines > 0 {
                    self.screen_mut().scroll_view_down(scroll_lines);
                }
            }
            _ => return Ok(false),
        }

        Ok(true)
    }

    /// Say the action under way is busy with `what` from now, rather than with its op's
    /// description, once it has said what it is doing more exactly.
    pub(crate) fn busy_with(&mut self, term: &mut Term, what: String) {
        let Some(busying) = self.state.busy.take() else {
            return;
        };
        if busying.spinner.finish() {
            self.stage_redraw();
        }
        self.state.busy = Some(Busying {
            spinner: term.busy(&what, busying.style),
            what,
            style: busying.style,
        });
    }

    /// Wait for GitHub's answer for a PR on screen, as `asking` asks for it, in place of any it
    /// was asked for before, whose answer is dropped. Outside tests nothing waits for it: it is
    /// taken as the event loop finds it has arrived.
    pub(crate) fn ask_github(&mut self, asking: Option<crate::ops::pr::AskingGitHub>) -> Res<()> {
        let Some(asking) = asking else {
            return Ok(());
        };
        let pr = Rc::clone(&asking.pr);
        if let Some(asked) = self.state.asking_github.replace(asking) {
            if let Some(pr_state) = asked.pr.pr() {
                pr_state.asking.set(false);
            }
            self.redecorate_pr(&asked.pr);
        }
        if let Some(pr_state) = pr.pr() {
            pr_state.asking.set(true);
        }
        self.redecorate_pr(&pr);
        if !self.state.enable_async_cmds {
            self.take_github_answer(true)?;
        }
        Ok(())
    }

    /// Draw the screens showing `pr` again, without rendering their diffs again.
    pub(crate) fn redecorate_pr(&mut self, pr: &Rc<crate::pr::OpenThreads>) {
        for screen in &mut self.state.screens {
            if screen.threads.as_ref().is_some_and(|on| Rc::ptr_eq(on, pr)) {
                screen.redecorate();
            }
        }
        self.stage_redraw();
    }

    /// Take GitHub's answer for a PR on screen (see [`crate::ops::pr::apply_answer`]), if it has
    /// arrived, or once it has, if `wait`, as before what writes to GitHub.
    pub(crate) fn take_github_answer(&mut self, wait: bool) -> Res<()> {
        let Some(answer) = self
            .state
            .asking_github
            .as_ref()
            .and_then(|asking| asking.answer(wait))
        else {
            return Ok(());
        };
        let asked = self.state.asking_github.take().unwrap();
        crate::ops::pr::apply_answer(self, asked, answer)
    }

    pub(crate) fn handle_op(&mut self, op: Op, term: &mut Term) -> Res<()> {
        if self.state.read_only && op.writes() {
            return Ok(());
        }
        let item_data = self.screen().selected_target();
        let implementation = op.clone().implementation();

        if let Some(mut action) = implementation.get_action(&item_data) {
            let what = op.doing().into_owned();
            let style = crate::style::Style::from(&self.state.config.style.info_msg);
            self.state.busy = Some(Busying {
                spinner: term.busy(&what, style),
                what,
                style,
            });
            let result = Rc::get_mut(&mut action).unwrap()(self, term);
            if let Some(busying) = self.state.busy.take()
                && busying.spinner.finish()
            {
                self.stage_redraw();
            }
            self.handle_result(result)?;
            if !self.state.inhibit_close_menu {
                self.close_menu();
            }
            self.state.inhibit_close_menu = false;
        } else if matches!(op, Op::Show | Op::ShowOrUnfold) {
            let hint = self.screen().unmarked_commits_hint();
            self.display_error(match hint {
                Some(hint) => format!("No commit to open: {hint}"),
                None => "Nothing to open here".to_owned(),
            });
        }

        Ok(())
    }

    fn handle_result<T>(&mut self, result: Res<T>) -> Res<()> {
        match result {
            Ok(_) => Ok(()),
            Err(Error::NoMoreEvents) => Err(Error::NoMoreEvents),
            Err(Error::PromptAborted) => Ok(()),
            Err(error) => {
                self.state
                    .current_cmd_log
                    .push(CmdLogEntry::Error(error.to_string()));

                Ok(())
            }
        }
    }

    /// What a screen opened now should render with: the viewport it will get,
    /// and the features currently selected.
    pub(crate) fn render_params(&self, size: (u16, u16)) -> RenderParams {
        RenderParams {
            size,
            features: self.overlay(),
            context: self.state.context.clone(),
            difftastic: self.state.difftastic(),
            difftastic_all: false,
            markdown: self.state.markdown(),
            streaming: self.state.enable_async_cmds,
            config: Arc::clone(&self.state.config),
        }
    }

    pub fn close_menu(&mut self) {
        let hide = self.screen().menu.is_some() && !self.screen().show_menu;
        self.state.pending_menu = self.base_menu().map(|menu| PendingMenu {
            is_hidden: hide,
            ..PendingMenu::init(menu)
        });
    }

    /// The menu to fall back to once a pending one closes: a screen with its own
    /// keymap (the interactive rebase todo) imposes it for as long as it is up.
    pub(crate) fn base_menu(&self) -> Option<Menu> {
        self.screen().menu.or_else(|| root_menu(&self.state.config))
    }

    pub fn inhibit_close_menu(&mut self) {
        self.state.inhibit_close_menu = true;
    }

    pub(crate) fn screen_mut(&mut self) -> &mut Screen {
        self.state.screens.last_mut().expect("No screen")
    }

    pub(crate) fn screen(&self) -> &Screen {
        self.state.screens.last().expect("No screen")
    }

    /// Displays an `Info` message to the CmdLog.
    pub fn display_info<S: Into<Cow<'static, str>>>(&mut self, message: S) {
        self.state
            .current_cmd_log
            .push(CmdLogEntry::Info(message.into().into_owned()));
    }

    /// Displays an `Error` message to the CmdLog.
    pub fn display_error<S: Into<Cow<'static, str>>>(&mut self, message: S) {
        self.state
            .current_cmd_log
            .push(CmdLogEntry::Error(message.into().into_owned()));
    }

    /// Runs a `Command` and handles its output.
    /// Will block awaiting its completion.
    pub fn run_cmd(&mut self, term: &mut Term, input: &[u8], cmd: Command) -> Res<()> {
        self.run_cmd_async(term, input, cmd)?;
        self.await_pending_cmd_drawing(term)?;
        self.handle_pending_cmd(term)?;
        Ok(())
    }

    /// Runs a `Command` and handles its output asynchronously (if async commands are enabled).
    /// Will return `Ok(())` if one is already running.
    pub fn run_cmd_async(&mut self, term: &mut Term, input: &[u8], cmd: Command) -> Res<()> {
        let shown = crate::cmd_log::command_args(&cmd);
        self.run_cmd_async_shown(term, input, cmd, shown, None)
    }

    /// Run `cmd` as [`Self::run_cmd_async`] does, and do `then` once it has finished, if it
    /// succeeded.
    pub(crate) fn run_cmd_async_then(
        &mut self,
        term: &mut Term,
        cmd: Command,
        then: AfterCmd,
    ) -> Res<()> {
        let shown = crate::cmd_log::command_args(&cmd);
        self.run_cmd_async_shown(term, &[], cmd, shown, Some(then))
    }

    /// Run `command` with `sh -c` and `env` set, as [`Self::run_cmd_async`]
    /// runs a command, shown as it is written rather than as `sh -c` and it.
    pub(crate) fn run_shell_async(
        &mut self,
        term: &mut Term,
        command: &str,
        env: Vec<(&'static str, String)>,
    ) -> Res<()> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command]).envs(env);
        self.run_cmd_async_shown(term, &[], cmd, command.to_owned().into(), None)
    }

    fn run_cmd_async_shown(
        &mut self,
        term: &mut Term,
        input: &[u8],
        mut cmd: Command,
        shown: Cow<'static, str>,
        then: Option<AfterCmd>,
    ) -> Res<()> {
        cmd.env("CLICOLOR_FORCE", "1"); // No guarantee, but modern tools seem to implement this

        if self.state.pending_cmd.is_some() {
            return Err(Error::CmdAlreadyRunning);
        }

        cmd.current_dir(self.state.workspace_root()?);

        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let log_entry = self.state.current_cmd_log.push_cmd(shown);

        ui::ui(term, &mut self.state)?;

        let mut child = cmd.spawn().map_err(Error::SpawnCmd)?;

        // Its input is written and its output read while it runs, on threads of
        // their own: a command that fills a pipe waits until there is room.
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let stdin = std::thread::spawn(move || stdin.write_all(&input));
        let stdout = read_to_end_on_thread(child.stdout.take().unwrap());
        let stderr = read_to_end_on_thread(child.stderr.take().unwrap());

        self.state.pending_cmd = Some(PendingCmd {
            child,
            then,
            log_entry,
            stdin,
            stdout,
            stderr,
        });

        if !self.state.enable_async_cmds {
            self.await_pending_cmd()?;
        }

        Ok(())
    }

    /// Wait for the pending command to exit, drawing the screen every [`ui::cmd_log::SPINNER_STEP`] meanwhile,
    /// so that its spinner turns. Whether it has exited is checked more often than that, so that
    /// waiting adds little to the time the command takes.
    fn await_pending_cmd_drawing(&mut self, term: &mut Term) -> Res<()> {
        const CHECK_STEP: Duration = Duration::from_millis(10);
        let mut drawn = Instant::now();
        while let Some(PendingCmd { child, .. }) = &mut self.state.pending_cmd {
            if child.try_wait().map_err(Error::CouldntAwaitCmd)?.is_some() {
                break;
            }
            if drawn.elapsed() >= ui::cmd_log::SPINNER_STEP {
                ui::ui(term, &mut self.state)?;
                drawn = Instant::now();
            }
            std::thread::sleep(CHECK_STEP);
        }
        Ok(())
    }

    fn await_pending_cmd(&mut self) -> Res<()> {
        if let Some(PendingCmd { child, .. }) = &mut self.state.pending_cmd {
            child.wait().map_err(Error::CouldntAwaitCmd)?;
        }
        Ok(())
    }

    /// Handles any pending_cmd in State without blocking. Returns `true` if a cmd was handled.
    fn handle_pending_cmd(&mut self, term: &mut Term) -> Res<()> {
        let Some(PendingCmd { ref mut child, .. }) = self.state.pending_cmd else {
            return Ok(());
        };

        let Some(status) = child.try_wait().map_err(Error::CouldntAwaitCmd)? else {
            return Ok(());
        };

        log::debug!("pending cmd finished with {status:?}");

        let mut pending = self.state.pending_cmd.take().unwrap();
        let then = pending.then.take();
        let result = write_child_output_to_log(pending, status);
        self.update_screens()?;
        result?;
        if let Some(then) = then
            && status.success()
        {
            then(self, term)?;
        }

        Ok(())
    }

    pub fn run_cmd_interactive(&mut self, term: &mut Term, mut cmd: Command) -> Res<()> {
        cmd.env("CLICOLOR_FORCE", "1"); // No guarantee, but modern tools seem to implement this

        if self.state.pending_cmd.is_some() {
            return Err(Error::CmdAlreadyRunning);
        }

        cmd.current_dir(self.state.workspace_root()?);

        self.state
            .current_cmd_log
            .push_cmd_with_output(&cmd, "\n".into());
        self.redraw_now(term)?;

        eprint!("\r");

        cmd.stdin(term.foreground_input().map_err(Error::Term)?);
        // Redirect stderr so we can capture it via `Child::wait_with_output()`
        cmd.stderr(Stdio::piped());

        term.reset_term_stay_on_alt_screeen(&self.state.config)
            .map_err(Error::Term)?;

        let mut child = cmd.spawn().map_err(Error::SpawnCmd)?;

        // Drop stdin as `Child::wait_with_output` would
        drop(child.stdin.take());

        let mut stderr = Vec::new();

        tee(
            child.stderr.as_mut(),
            &mut [&mut std::io::stderr(), &mut stderr],
        )
        .map_err(Error::Term)?;

        let status = child.wait().map_err(Error::CouldntAwaitCmd)?;

        term.setup_term(&self.state.config).map_err(Error::Term)?;

        let out_utf8 = String::from_utf8(strip_ansi_escapes::strip(stderr.clone()))
            .expect("Error turning command output to String");

        self.state.current_cmd_log.clear();
        self.state
            .current_cmd_log
            .push_cmd_with_output(&cmd, out_utf8.clone().into());

        term.clear().map_err(Error::Term)?;
        self.update_screens()?;

        if !status.success() {
            // Its stderr went to the terminal too, but the screen is drawn over it.
            return Err(Error::CmdBadExit(
                crate::cmd_log::command_args(&cmd).into_owned(),
                status.code(),
                out_utf8,
            ));
        }

        Ok(())
    }

    pub fn hide_menu(&mut self) {
        if let Some(ref mut menu) = self.state.pending_menu {
            menu.is_hidden = true;
        }
    }

    fn unhide_menu(&mut self) {
        if let Some(ref mut menu) = self.state.pending_menu {
            menu.is_hidden = false;
        }
    }

    pub(crate) fn selected_rev(&self) -> Option<Rev> {
        self.screen().get_selected_item().data.rev()
    }

    /// Ask the user something, while the action that asks waits for the answer: the spinner saying
    /// what it is busy with stops while they answer, and, once they have, the question goes at
    /// once, and the spinner starts again, as the action goes on and may block again.
    fn asking<T>(
        &mut self,
        term: &mut Term,
        ask: impl FnOnce(&mut Self, &mut Term) -> Res<T>,
    ) -> Res<T> {
        let paused = self.state.busy.take().map(|busying| {
            busying.spinner.finish();
            (busying.what, busying.style)
        });
        let answer = ask(self, term);
        // An action not answered, as when the question is cancelled, ends at once.
        if let (Some((what, style)), Ok(_)) = (paused, &answer) {
            self.redraw_now(term)?;
            self.state.busy = Some(Busying {
                spinner: term.busy(&what, style),
                what,
                style,
            });
        }
        answer
    }

    pub(crate) fn prompt(&mut self, term: &mut Term, params: &PromptParams) -> Res<String> {
        self.asking(term, |app, term| app.ask_prompt(term, params))
    }

    fn ask_prompt(&mut self, term: &mut Term, params: &PromptParams) -> Res<String> {
        let default = (params.create_default_value)(self);

        // A prompt with nothing to say says nothing: the key that opened it
        // already said what is being answered. Prefilled, the default is the
        // answer being edited rather than the one an empty answer falls back
        // to — it is on the line, so naming it again says nothing either.
        let prompt_text = match (params.prompt.as_ref(), &default) {
            ("", _) => Cow::Borrowed(""),
            (_, _) if params.bare => params.prompt.clone(),
            (prompt, Some(default)) if !params.prefill => format!("{prompt} ({default}):").into(),
            (prompt, _) => format!("{prompt}:").into(),
        };

        if params.hide_menu {
            self.hide_menu();
        }

        self.state.prompt.set(prompt::PromptData {
            prompt_text,
            bare: params.bare,
            completions: vec![],
            completion_index: 0,
        });

        if params.prefill
            && let Some(default) = default
        {
            self.state.prompt.state.value = default;
            self.state.prompt.state.move_to(usize::MAX);
        }
        self.state.prompt.start_history(params.history.as_ref())?;

        let result = self.handle_prompt(term, params);

        self.unhide_menu();
        self.state.prompt.reset();

        result
    }

    fn handle_prompt(&mut self, term: &mut Term, params: &PromptParams) -> Res<String> {
        self.redraw_now(term)?;

        loop {
            let event = term.read_event()?;
            let was = self.state.prompt.state.value.clone();
            let used = match (&event, &params.on_key) {
                (Event::Key(key), Some(on_key)) if key.kind == event::KeyEventKind::Press => {
                    on_key(self, *key)
                }
                _ => KeyUse::Typed,
            };
            match used {
                KeyUse::Typed => self.handle_event(term, event)?,
                KeyUse::Taken => {}
                KeyUse::Answers => self.state.prompt.state.status = text_input::Status::Done,
            }

            if self.state.prompt.state.status == text_input::Status::Done {
                let value = get_prompt_result(params, self)?;
                if let Some(kind) = &params.history {
                    self.state.prompt.remember(kind, &value)?;
                }
                return Ok(value);
            } else if self.state.prompt.state.status == text_input::Status::Aborted {
                return Err(Error::PromptAborted);
            }
            if let Some(on_edit) = &params.on_edit
                && self.state.prompt.state.value != was
            {
                let value = self.state.prompt.state.value.clone();
                on_edit(self, &value);
            }

            self.redraw_now(term)?;
        }
    }

    pub fn confirm(&mut self, term: &mut Term, prompt: impl Into<Cow<'static, str>>) -> Res<()> {
        let prompt = prompt.into();
        self.asking(term, |app, term| app.ask_confirm(term, prompt))
    }

    fn ask_confirm(&mut self, term: &mut Term, prompt: Cow<'static, str>) -> Res<()> {
        self.hide_menu();
        self.state.prompt.set(prompt::PromptData {
            prompt_text: prompt,
            bare: false,
            completions: vec![],
            completion_index: 0,
        });

        let result = self.handle_confirm(term);

        self.unhide_menu();
        self.state.prompt.reset();

        result
    }

    fn handle_confirm(&mut self, term: &mut Term) -> Res<()> {
        self.redraw_now(term)?;
        loop {
            let event = term.read_event()?;
            self.handle_event(term, event)?;

            match self.state.prompt.state.value.as_str() {
                "y" => {
                    return Ok(());
                }
                "" => (),
                _ => {
                    return Err(Error::PromptAborted);
                }
            }

            self.redraw_now(term)?;
        }
    }

    /// Show a picker and wait for user to select an item or cancel.
    ///
    /// Returns:
    /// - `Ok(Some(data))` - User selected an item
    /// - `Ok(None)` - User cancelled (Esc or Ctrl-C)
    /// - `Err(e)` - An error occurred
    ///
    /// # Example
    /// ```ignore
    /// let items = vec![
    ///     PickerItem::new("main", PickerData::Item("main".to_string())),
    ///     PickerItem::new("develop", PickerData::Item("develop".to_string())),
    /// ];
    /// let picker = PickerState::new("Select branch", items, false);
    ///
    /// match app.pick(term, picker)? {
    ///     Some(PickerData::Item(name)) => {
    ///         // User selected a branch
    ///         println!("Selected: {}", name);
    ///     }
    ///     Some(PickerData::CustomInput(_)) => {
    ///         // Should not happen when allow_custom_input is false
    ///     }
    ///     None => {
    ///         // User cancelled
    ///         println!("Cancelled");
    ///     }
    /// }
    /// ```
    pub fn pick(&mut self, term: &mut Term, picker_state: PickerState) -> Res<Option<PickerData>> {
        Ok(self
            .pick_or_set_key(term, picker_state)?
            .map(|picked| match picked {
                Picked::Item(data) => data,
                Picked::KeySet(..) => unreachable!("only a picker assigning keys sets them"),
            }))
    }

    /// [`App::pick`], for a picker whose items can be given keys.
    pub(crate) fn pick_or_set_key(
        &mut self,
        term: &mut Term,
        picker_state: PickerState,
    ) -> Res<Option<Picked>> {
        self.asking(term, |app, term| {
            app.state.picker = Some(picker_state);
            let result = app.handle_picker(term, &mut |_, _| Ok(()));
            app.state.picker = None;
            result
        })
    }

    /// [`App::pick`], calling `preview` with each item the cursor stops on.
    pub(crate) fn pick_previewing(
        &mut self,
        term: &mut Term,
        picker_state: PickerState,
        preview: &mut dyn FnMut(&mut App, &PickerData) -> Res<()>,
    ) -> Res<Option<PickerData>> {
        let result = self.asking(term, |app, term| {
            app.state.picker = Some(picker_state);
            let result = app.handle_picker(term, preview);
            app.state.picker = None;
            result
        });

        Ok(result?.map(|picked| match picked {
            Picked::Item(data) => data,
            Picked::KeySet(..) => unreachable!("only a picker assigning keys sets them"),
        }))
    }

    /// Run `picker_state`, a picker whose caller wants all of the items it lists, or what was
    /// typed, rather than one item: the picker as it ended.
    pub(crate) fn pick_listed(
        &mut self,
        term: &mut Term,
        picker_state: PickerState,
    ) -> Res<PickerState> {
        self.asking(term, |app, term| {
            app.state.picker = Some(picker_state);
            let result = app.handle_picker(term, &mut |_, _| Ok(()));
            let picker = app
                .state
                .picker
                .take()
                .expect("the picker is open until it ends");
            result.map(|_| picker)
        })
    }

    /// Choose a commit by moving around a log view: the screen is pushed with
    /// its own keymap, and the loop runs until `select_commit` names one or the
    /// screen is closed.
    pub fn pick_commit(&mut self, term: &mut Term) -> Res<Option<String>> {
        let params = self.render_params(self.screen().size);
        let selected = match &self.screen().get_selected_item().data {
            crate::item_data::ItemData::Commit { oid, .. } => Some(oid.clone()),
            _ => None,
        };
        // The selected commit has to be found among the rows, so they are all
        // drawn first.
        let params = RenderParams {
            streaming: params.streaming && selected.is_none(),
            ..params
        };
        self.state.screens.push(screen::pager::log(
            Arc::clone(&self.state.config),
            self.state.repo()?,
            params,
            COMMIT_PICK_LIMIT,
            vec![],
            None,
        )?);
        self.screen_mut().menu = Some(Menu::CommitPicker);
        self.close_menu();

        // Start on the commit that was already selected, if there was one.
        if let Some(selected) = selected {
            self.screen_mut().select_matching(|data| {
                matches!(data, crate::item_data::ItemData::Commit { oid, .. } if *oid == selected)
            });
        }

        let depth = self.state.screens.len();
        self.redraw_now(term)?;

        loop {
            let event = term.read_event()?;
            self.handle_event(term, event)?;

            if let Some(oid) = self.state.picked_commit.take() {
                self.state.screens.truncate(depth - 1);
                self.close_menu();
                return Ok(Some(oid));
            }
            if self.state.screens.len() < depth {
                return Ok(None); // The screen was closed: nothing picked.
            }

            self.redraw_now(term)?;
        }
    }

    fn handle_picker(
        &mut self,
        term: &mut Term,
        preview: &mut dyn FnMut(&mut App, &PickerData) -> Res<()>,
    ) -> Res<Option<Picked>> {
        self.redraw_now(term)?;
        let selected = |app: &App| {
            app.state
                .picker
                .as_ref()
                .and_then(|picker| picker.selected())
                .map(|item| item.data.clone())
        };
        let mut previewed = selected(self);

        loop {
            let event = term.read_event()?;
            self.handle_event(term, event)?;

            if let Some(ref picker) = self.state.picker {
                let selected = || picker.selected().map(|item| item.data.clone());
                match *picker.status() {
                    PickerStatus::Done => return Ok(selected().map(Picked::Item)),
                    PickerStatus::KeySet(key) => {
                        return Ok(selected().map(|data| Picked::KeySet(key, data)));
                    }
                    // User cancelled - this is not an error
                    PickerStatus::Cancelled | PickerStatus::Switched => return Ok(None),
                    PickerStatus::Active => (),
                }
            }

            // Only once the keys that came together are handled, so that an
            // arrow held down does not preview every item it passes.
            let now = selected(self);
            if now != previewed && !matches!(term.poll_event(Duration::ZERO), Ok(true)) {
                if let Some(data) = &now {
                    preview(self, data)?;
                }
                previewed = now;
            }

            self.redraw_now(term)?;
        }
    }

    /// The feature that `key` toggles in the picker's one row, if any. A key
    /// that runs a command or opens a view does nothing there.
    fn feature_with_key_in_one_row(&self, key: event::KeyEvent) -> Option<String> {
        let picker = self.state.picker.as_ref()?;
        let quit = &self.state.config.picker_bindings.quit;
        match (key.code, key.modifiers) {
            (event::KeyCode::Char(c), event::KeyModifiers::NONE)
                if picker.is_one_row()
                    && !c.is_ascii_digit()
                    && !quit.iter().any(|b| b == &vec![(key.modifiers, key.code)]) =>
            {
                self.feature_with_key(c).filter(|name| {
                    let general = &self.state.config.general;
                    !general.commands.contains_key(name)
                        && !general.views.contains_key(name)
                        && !crate::ops::pr::is_agent_prompt(&self.state.config, name)
                })
            }
            _ => None,
        }
    }

    /// The feature that `key` toggles, the command that it runs or the view
    /// that it opens, by name, if any.
    fn feature_with_key(&self, key: char) -> Option<String> {
        self.state
            .feature_keys
            .iter()
            .find(|(_, held)| **held == key)
            .map(|(feature, _)| feature.clone())
    }

    fn handle_picker_input(&mut self, key: event::KeyEvent) -> Res<()> {
        if key.kind != event::KeyEventKind::Press {
            return Ok(());
        }

        // Nothing is typed in theme mode's one row, so a feature key toggles its
        // feature there as at the top level, and themes can be judged with it on
        // and off. A digit there selects a theme, and `picker.quit` quits.
        if let Some(feature) = self.feature_with_key_in_one_row(key) {
            return crate::ops::editor::toggle_feature(self, &feature);
        }

        let key_combo = vec![(key.modifiers, key.code)];
        let bound_to = |op: Option<&Op>| {
            op.is_some_and(|op| {
                self.state
                    .config
                    .bindings
                    .list(&Menu::Root)
                    .any(|binding| &binding.op == op && binding.keys == key_combo)
            })
        };
        let picker = self.state.picker.as_ref();
        let closes = bound_to(picker.and_then(PickerState::closing_op));
        let switches = bound_to(picker.and_then(PickerState::switching_op));

        if let Some(ref mut picker) = self.state.picker {
            let bindings = &self.state.config.picker_bindings;
            let typed = match (key.code, key.modifiers) {
                (
                    event::KeyCode::Char(c),
                    event::KeyModifiers::NONE | event::KeyModifiers::SHIFT,
                ) => Some(c),
                _ => None,
            };

            if bindings.next.iter().any(|b| b == &key_combo) {
                picker.next();
            } else if bindings.previous.iter().any(|b| b == &key_combo) {
                picker.previous();
            } else if bindings.done.iter().any(|b| b == &key_combo) {
                picker.done();
            } else if bindings.cancel.iter().any(|b| b == &key_combo) {
                picker.cancel();
            } else if bindings.toggle_list.iter().any(|b| b == &key_combo) {
                picker.toggle_one_row();
            } else if picker.is_one_row() {
                // Nothing is typed here, so a letter can quit and a digit select.
                if closes || bindings.quit.iter().any(|b| b == &key_combo) {
                    picker.cancel();
                } else if let Some(digit) = typed.and_then(|c| c.to_digit(10)) {
                    picker.select_number(digit as usize);
                }
            } else if picker.assigns_keys() {
                // A letter sets a key here, but not the quit letter or the key
                // that opened the picker, which are bound at the top level and
                // so could not be set anyway. In columns, left and right move
                // between them.
                if picker.grid().is_some() && key.code == event::KeyCode::Left {
                    picker.move_column(-1);
                } else if picker.grid().is_some() && key.code == event::KeyCode::Right {
                    picker.move_column(1);
                } else if closes || bindings.quit.iter().any(|b| b == &key_combo) {
                    picker.cancel();
                } else if let Some(c) = typed {
                    picker.set_key(c);
                }
            } else if switches {
                picker.switch();
            } else {
                // Text input - delegate to text state
                picker.input_state.handle_key_event(key);
                picker.update_filter();
            }
        }
        Ok(())
    }
}

/// `features`, then `theme`: last, so that it has its way over a feature that
/// sets the same keys, as delta resolves a conflict between features in favour
/// of the later one.
fn overlay(features: &[String], theme: Option<&str>) -> Rc<[String]> {
    features
        .iter()
        .cloned()
        .chain(theme.map(str::to_owned))
        .collect()
}

fn get_prompt_result(params: &PromptParams, app: &mut App) -> Res<String> {
    let input = app.state.prompt.state.value.as_str();
    if params.prefill {
        return Ok(input.to_owned());
    }

    let default_value = (params.create_default_value)(app);

    let value = match (input, &default_value) {
        ("", None) => "",
        ("", Some(selected)) => selected,
        (value, _) => value,
    };

    Ok(value.to_string())
}

fn tee(maybe_input: Option<&mut impl Read>, outputs: &mut [&mut dyn Write]) -> std::io::Result<()> {
    let Some(input) = maybe_input else {
        return Ok(());
    };

    let mut buf = [0u8; 1024];

    loop {
        let num_read = input.read(&mut buf)?;
        if num_read == 0 {
            break;
        }

        let buf = &buf[..num_read];
        for output in &mut *outputs {
            output.write_all(buf)?;
        }
    }

    Ok(())
}

fn rebase_todo_screen(
    config: &Arc<Config>,
    repo: &Rc<Repository>,
    params: RenderParams,
    todo: RebaseTodo,
) -> Res<Screen> {
    screen::rebase_todo::create(
        Arc::clone(config),
        Rc::clone(repo),
        params,
        Rc::new(RefCell::new(todo)),
    )
}

/// How far back [`App::pick_commit`] lists commits.
const COMMIT_PICK_LIMIT: usize = 256;

/// How long the terminal's width must hold before the screens are rendered again at it, so that
/// a burst of resizes runs the renderer once. Terminals delay their own resize signals too: kitty
/// by 100ms where the system does not report the end of a resize, Ghostty by 25ms.
const RESIZE_RENDER_DELAY: Duration = Duration::from_millis(50);

pub(crate) fn root_menu(config: &Config) -> Option<Menu> {
    if config.general.always_show_help.enabled {
        Some(Menu::Help)
    } else {
        None
    }
}

/// A command started by [`App::run_cmd_async`], with the threads writing its
/// input and reading its output.
/// What to do once a command has finished, if it succeeded.
pub(crate) type AfterCmd = Box<dyn FnOnce(&mut App, &mut Term) -> Res<()>>;

struct PendingCmd {
    child: Child,
    /// What to do once it has finished, if it succeeded.
    then: Option<AfterCmd>,
    log_entry: Arc<RwLock<CmdLogEntry>>,
    stdin: JoinHandle<std::io::Result<()>>,
    stdout: JoinHandle<std::io::Result<Vec<u8>>>,
    stderr: JoinHandle<std::io::Result<Vec<u8>>>,
}

fn read_to_end_on_thread(
    mut pipe: impl Read + Send + 'static,
) -> JoinHandle<std::io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut bytes = vec![];
        pipe.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

fn write_child_output_to_log(pending: PendingCmd, status: std::process::ExitStatus) -> Res<()> {
    let mut log = pending.log_entry.write().unwrap();

    let CmdLogEntry::Cmd { args, out: out_log } = log.deref_mut() else {
        unreachable!("pending_cmd is always CmdLogEntry::Cmd variant");
    };

    let join = |handle: JoinHandle<std::io::Result<Vec<u8>>>| {
        handle
            .join()
            .expect("reading a command's output panicked")
            .map_err(Error::CouldntReadCmdOutput)
    };
    let err_bytes = join(pending.stderr)?;
    let mut out_bytes = err_bytes.clone();
    out_bytes.extend(join(pending.stdout)?);

    let out_string = String::from_utf8_lossy(&out_bytes).to_string();
    *out_log = Some(out_string.into());

    if !status.success() {
        return Err(Error::CmdBadExit(
            args.to_string(),
            status.code(),
            String::from_utf8_lossy(&err_bytes).into_owned(),
        ));
    }

    pending
        .stdin
        .join()
        .expect("writing a command's input panicked")
        .map_err(Error::Term)
}

type DefaultFn = Box<dyn Fn(&App) -> Option<String>>;
type EditFn = Box<dyn Fn(&mut App, &str)>;

pub(crate) struct PromptParams {
    pub prompt: Cow<'static, str>,
    pub create_default_value: DefaultFn,
    pub hide_menu: bool,
    /// Put the default value in the prompt for the user to edit, rather than
    /// keeping it as what an empty answer means.
    pub prefill: bool,
    pub history: Option<prompt::HistoryKind>,
    /// Draw `prompt` alone in front of the line typed on, as less and vim draw
    /// `/` for a search, rather than as a question.
    pub bare: bool,
    /// Called with the answer each time it is edited, before it is given.
    pub on_edit: Option<EditFn>,
    /// Called with each key before it edits the line, to take it for something else.
    pub on_key: Option<KeyFn>,
}

/// What a prompt's [`PromptParams::on_key`] did with a key.
pub(crate) enum KeyUse {
    /// Nothing: the key edits the line, as it would have.
    Typed,
    /// Used it: the line is not edited.
    Taken,
    /// Used it to give the answer, as enter does.
    Answers,
}

pub(crate) type KeyFn = Box<dyn Fn(&mut App, event::KeyEvent) -> KeyUse>;

impl Default for PromptParams {
    fn default() -> Self {
        Self {
            prompt: "".into(),
            create_default_value: Box::new(|_| None),
            hide_menu: true,
            prefill: false,
            history: None,
            bare: false,
            on_edit: None,
            on_key: None,
        }
    }
}

/// Resolve `file` (with optional `repo` and explicit `--root`) to `(workspace_root, disk_path,
/// display_path)`. Works inside or outside a git repository.
fn resolve_file_target(
    repo: Option<&Repository>,
    explicit_root: Option<&std::path::Path>,
    file: &std::path::Path,
) -> Res<(std::path::PathBuf, std::path::PathBuf, String)> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let candidate = if file.is_absolute() {
        file.to_path_buf()
    } else {
        let from_cwd = cwd.join(file);
        if from_cwd.exists() {
            from_cwd
        } else if let Some(root) = explicit_root {
            root.join(file)
        } else if let Some(workdir) = repo.and_then(Repository::workdir) {
            workdir.join(file)
        } else {
            from_cwd
        }
    };
    let disk_path = std::fs::canonicalize(&candidate).unwrap_or(candidate);
    let root = if let Some(root) = explicit_root {
        std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
    } else if let Some(workdir) = repo.and_then(Repository::workdir) {
        std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf())
    } else {
        disk_path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| cwd.clone())
    };
    let rel = disk_path.strip_prefix(&root).map_err(|_| {
        Error::LocalPr(format!(
            "{} is outside the project root at {}",
            file.display(),
            root.display()
        ))
    })?;
    let display_path = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    Ok((root, disk_path, display_path))
}
