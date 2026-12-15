#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
mod activation;
mod naming;
mod startup;
mod tray;
mod updater;
mod watch;

use rune::{
    App, AppHandle, AppSpec, Chrome, Color, Cx, El, FileDialogOptions, ScrollSpec, Tx, Waker, col,
    el, row, text, tok::TextStyle,
};
use std::{
    path::Path,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};
use watch::{Action, Activity, Outcome, Snapshot, file_name};

const APP_NAME: &str = "Prudown";
const APP_ID: &str = "io.prudown.Prudown";

#[derive(Clone, Copy, Default, PartialEq)]
enum Page {
    #[default]
    Activity,
    Settings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum SetupStep {
    #[default]
    Folders,
    Preferences,
}

struct State {
    snapshot: Snapshot,
    sender: Option<Sender<Action>>,
    updates: Option<Receiver<Snapshot>>,
    ready: bool,
    dialog_error: Option<String>,
    page: Page,
    setup_step: SetupStep,
    setup_startup: bool,
    setup_watch: bool,
    background: bool,
    handle: Option<AppHandle<State>>,
    tray: Option<tray::Tray>,
    tray_available: bool,
    updater: Option<(Sender<updater::Request>, Receiver<updater::Event>)>,
    app_update: AppUpdate,
}

#[derive(Default)]
struct AppUpdate {
    release: Option<updater::Release>,
    installer: Option<updater::Installer>,
    phase: UpdatePhase,
}

#[derive(Default)]
enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    Current,
    Downloading,
    Failed(String),
}

impl Default for State {
    fn default() -> Self {
        Self {
            snapshot: Snapshot::default(),
            sender: None,
            updates: None,
            ready: false,
            dialog_error: None,
            page: Page::default(),
            setup_step: SetupStep::default(),
            setup_startup: false,
            setup_watch: true,
            background: false,
            handle: None,
            tray: None,
            tray_available: false,
            updater: None,
            app_update: AppUpdate::default(),
        }
    }
}

impl State {
    fn send(&mut self, action: Action) {
        self.dialog_error = None;
        if let Some(sender) = &self.sender
            && sender.send(action).is_err()
        {
            self.dialog_error =
                Some("The folder watcher stopped. Restart Prudown to resume.".into());
        }
    }

    fn can_watch(&self) -> bool {
        self.ready
            && !self.snapshot.blocked
            && self.snapshot.settings.setup_complete
            && !self.snapshot.settings.folders.is_empty()
    }

    fn request_update(&mut self, request: updater::Request, phase: UpdatePhase) {
        self.app_update.phase = if self
            .updater
            .as_ref()
            .is_some_and(|(worker, _)| worker.send(request).is_ok())
        {
            phase
        } else {
            UpdatePhase::Failed("Restart Prudown to check for updates.".into())
        };
    }

    fn automatic_updates(&self) -> bool {
        self.ready
            && !self.snapshot.blocked
            && self.snapshot.settings.setup_complete
            && self.snapshot.settings.automatic_updates
    }
}

fn setup(state: &mut State, wake: Waker) {
    if rune::is_headless() {
        state.ready = true;
        return;
    }
    let Some(directory) = dirs::config_dir().map(|path| path.join("prudown")) else {
        state.snapshot.blocked = true;
        state.snapshot.message = Some("Could not locate the system configuration folder.".into());
        state.ready = true;
        if let Some(handle) = &state.handle {
            handle.open();
        }
        return;
    };
    let (actions, inbox) = mpsc::channel();
    let (publish, updates) = mpsc::channel();
    state.sender = Some(actions);
    state.updates = Some(updates);
    state.updater = Some(updater::start(wake.clone()));
    thread::spawn(move || {
        watch::run(directory, inbox, |snapshot| {
            if publish.send(snapshot).is_ok() {
                wake();
            }
        });
    });
}

fn poll(state: &mut State, _: f64, _: &mut Tx) -> bool {
    let changed = poll_watcher(state);
    let mut update_changed = false;
    if let Some((_, events)) = &state.updater {
        for event in events.try_iter() {
            state.app_update.apply(event);
            update_changed = true;
        }
    }
    changed || update_changed
}

impl AppUpdate {
    fn apply(&mut self, event: updater::Event) {
        self.phase = match event {
            updater::Event::Checking => UpdatePhase::Checking,
            updater::Event::Checked(Ok(release)) => {
                if self.release.as_ref().map(|release| &release.version)
                    != release.as_ref().map(|release| &release.version)
                {
                    self.installer = None;
                }
                self.release = release;
                if self.release.is_some() {
                    UpdatePhase::Idle
                } else {
                    UpdatePhase::Current
                }
            }
            updater::Event::Checked(Err(error)) => {
                eprintln!("Prudown could not check for updates: {error}");
                UpdatePhase::Failed("Could not check for updates. Try again in a moment.".into())
            }
            updater::Event::Downloaded(version, result) => {
                if !self
                    .release
                    .as_ref()
                    .is_some_and(|release| release.version == version)
                {
                    return;
                }
                match result {
                    Ok(installer) => {
                        self.installer = Some(installer);
                        UpdatePhase::Idle
                    }
                    Err(error) => {
                        eprintln!("Prudown could not download the update: {error}");
                        UpdatePhase::Failed(
                            "Could not download or verify the installer. Try again.".into(),
                        )
                    }
                }
            }
        };
    }
}

fn poll_watcher(state: &mut State) -> bool {
    let Some(snapshot) = state
        .updates
        .as_ref()
        .and_then(|updates| updates.try_iter().last())
    else {
        return false;
    };
    let first = !state.ready;
    let before = (state.snapshot.settings.active, state.can_watch());
    let automatic_before = state.automatic_updates();
    state.snapshot = snapshot;
    state.ready = true;
    let automatic = state.automatic_updates();
    if automatic_before != automatic
        && let Some((worker, _)) = &state.updater
    {
        let _ = worker.send(updater::Request::SetAutomatic(automatic));
    }
    if first {
        state.setup_startup = state.snapshot.startup_enabled;
        if !state.snapshot.blocked {
            install_tray(state);
        }
        if state.background
            && (!state.tray_available || !state.snapshot.settings.setup_complete)
            && let Some(handle) = &state.handle
        {
            handle.open();
        }
    }
    let after = (state.snapshot.settings.active, state.can_watch());
    if (first || before != after)
        && let Some(tray) = &state.tray
    {
        tray.update(after.0, after.1);
    }
    true
}

fn install_tray(state: &mut State) {
    let Some(handle) = state.handle.clone() else {
        return;
    };
    use tray::Command;
    match tray::Tray::new(move |command, token| match command {
        Command::Open => {
            if let Some(token) = token {
                handle.activate(token);
            } else {
                handle.open();
            }
        }
        Command::Settings => {
            handle.update(|state, _| state.page = Page::Settings);
            handle.open();
        }
        Command::ToggleWatching => handle.update(|state, _| {
            if state.can_watch() {
                state.send(Action::Active(!state.snapshot.settings.active));
            }
        }),
        Command::Quit => handle.quit(),
    }) {
        Ok(tray) => {
            state.tray_available = tray::host_available();
            state.tray = Some(tray);
        }
        Err(error) => eprintln!("Prudown could not create its tray icon: {error}"),
    }
}

fn close_window(state: &mut State, tx: &mut Tx) {
    if state.tray.is_none() || !tray::host_available() {
        tx.quit();
    }
}

fn choose_folder(state: &mut State, tx: &mut Tx) {
    state.dialog_error = None;
    tx.open_folder(
        FileDialogOptions {
            title: "Choose a folder to watch".into(),
            directory: state.snapshot.settings.folders.first().cloned(),
            ..FileDialogOptions::default()
        },
        |state: &mut State, result, _| match result {
            Ok(Some(path)) => state.send(Action::Add(path)),
            Ok(None) => {}
            Err(error) => {
                state.dialog_error = Some(format!("Could not open the folder picker: {error}"))
            }
        },
    );
}

fn color(hex: &str) -> Color {
    rune::color::hex(hex).expect("valid palette color")
}

struct Palette {
    canvas: Color,
    surface: Color,
    border: Color,
    strong: Color,
    ink: Color,
    muted: Color,
    accent: Color,
    subtle: Color,
    accent_text: Color,
    on_accent: Color,
    warning: Color,
}

impl Palette {
    fn new() -> Self {
        Self {
            canvas: color("#0B0B0D"),
            surface: color("#141417"),
            border: color("#2A2A30"),
            strong: color("#A9EFC7"),
            ink: color("#F5F5F7"),
            muted: color("#A5A5AE"),
            accent: color("#A9EFC7"),
            subtle: color("#1D2822"),
            accent_text: color("#B9E9CC"),
            on_accent: color("#101814"),
            warning: color("#FFB69C"),
        }
    }
}

fn label(value: impl Into<String>, size: f32, weight: f32, ink: Color) -> El {
    text(value).font(TextStyle::new(size, weight)).color(ink)
}

fn button(
    key: impl Into<String>,
    title: &str,
    palette: &Palette,
    prominent: bool,
    enabled: bool,
) -> El {
    let (fill, ink) = if prominent && enabled {
        (palette.accent, palette.on_accent)
    } else {
        (
            palette.surface,
            if enabled { palette.ink } else { palette.muted },
        )
    };
    row()
        .key(key.into())
        .role("button")
        .label(title)
        .focusable(enabled)
        .disabled(!enabled)
        .focus_ring(2.0, 2.0, palette.strong)
        .h(36.0)
        .px(13.0)
        .center()
        .radius(8.0)
        .fill(fill)
        .hover(if enabled { fill.mix(ink, 0.09) } else { fill })
        .border(
            1.0,
            if prominent && enabled {
                fill
            } else {
                palette.border
            },
        )
        .child(label(title, 13.0, 600.0, ink))
}

fn card(palette: &Palette) -> El {
    col()
        .w_full()
        .fill(palette.surface)
        .border(1.0, palette.border)
        .radius(14.0)
}

fn status(state: &State, palette: &Palette) -> El {
    let active = state.snapshot.settings.active;
    let needs_folder =
        state.ready && !state.snapshot.blocked && state.snapshot.settings.folders.is_empty();
    let (title, description) = if state.snapshot.blocked {
        (
            "Watcher unavailable",
            "Resolve the error below to start watching.",
        )
    } else if !state.ready {
        ("Starting Prudown", "Loading your watched folders.")
    } else if needs_folder {
        ("No watched folders", "Add a folder to start naming files.")
    } else if state.snapshot.processing.is_some() {
        (
            "Naming a file",
            "Mirage is analyzing its contents on this device.",
        )
    } else if active {
        (
            "Watching for files",
            "New images and PDFs with generic or scrambled names will be renamed.",
        )
    } else {
        (
            "Watching is paused",
            "Start watching to rename new images and PDFs with generic or scrambled names.",
        )
    };
    let enabled = state.can_watch();
    let action = if needs_folder {
        "Choose folders"
    } else if active {
        "Pause"
    } else {
        "Start watching"
    };
    let content = row()
        .items_center()
        .gap(11.0)
        .grow(1.0)
        .shrink()
        .child(el().size(9.0, 9.0).radius(5.0).fill(if active {
            palette.strong
        } else {
            palette.muted
        }))
        .child(
            col()
                .gap(4.0)
                .grow(1.0)
                .shrink()
                .child(label(title, 15.0, 650.0, palette.ink))
                .child(label(description, 13.0, 400.0, palette.muted).wrap()),
        );
    row()
        .key("watch-status")
        .w_full()
        .gap(16.0)
        .items_center()
        .justify_between()
        .padding(16.0)
        .radius(12.0)
        .fill(palette.subtle)
        .child(content)
        .child(
            button(
                "watch-toggle",
                action,
                palette,
                !active,
                enabled || needs_folder,
            )
            .on_press(move |state: &mut State| {
                if needs_folder {
                    state.page = Page::Settings;
                } else if enabled {
                    state.send(Action::Active(!active));
                }
            }),
        )
}

fn folder_row(path: &Path, actionable: bool, palette: &Palette) -> El {
    let selected = path.to_owned();
    let title = file_name(path);
    let full_path = path.display().to_string();
    row()
        .key(format!("folder:{full_path}"))
        .items_center()
        .gap(12.0)
        .px(15.0)
        .py(11.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], palette.border)
        .child(folder_icon(palette))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(2.0)
                .child(label(title, 14.0, 600.0, palette.ink).truncate())
                .child(
                    label(&full_path, 12.0, 400.0, palette.muted)
                        .truncate_middle()
                        .help(full_path),
                ),
        )
        .child(
            button(
                format!("remove:{}", selected.display()),
                "Remove",
                palette,
                false,
                actionable,
            )
            .label(format!("Stop watching {}", file_name(&selected)))
            .on_press(move |state: &mut State| state.send(Action::Remove(selected.clone()))),
        )
}

fn folder_icon(palette: &Palette) -> El {
    el().size(36.0, 36.0)
        .radius(8.0)
        .fill(palette.subtle)
        .child(
            el().size(7.0, 5.0)
                .radius(1.5)
                .fill(palette.strong)
                .absolute(9.0, 10.0),
        )
        .child(
            el().size(18.0, 12.0)
                .radius(2.0)
                .fill(palette.strong)
                .absolute(9.0, 14.0),
        )
}

fn folder_card(state: &State, palette: &Palette) -> El {
    let folders = &state.snapshot.settings.folders;
    let enabled = state.ready && !state.snapshot.blocked;
    let heading = row()
        .items_center()
        .justify_between()
        .gap(12.0)
        .px(15.0)
        .py(13.0)
        .child(label("Watched folders", 16.0, 650.0, palette.ink).role("heading"))
        .child(
            button("add-folder", "+  Add folder", palette, false, enabled)
                .on_press_tx(choose_folder),
        );
    let mut section = card(palette).key("folders").child(heading);
    if folders.is_empty() {
        section = section.child(
            label(
                "Choose a folder to start watching.",
                13.0,
                400.0,
                palette.muted,
            )
            .px(15.0)
            .py(13.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.border),
        );
    }
    section.children(
        folders
            .iter()
            .map(|path| folder_row(path, enabled, palette)),
    )
}

fn activity_row(activity: &Activity, state: &State, palette: &Palette) -> El {
    let original = file_name(&activity.source);
    let id = activity.id;
    let (title, subtitle, marker, action) = match &activity.outcome {
        Outcome::Renamed(target) => (
            file_name(target),
            format!("From {original}"),
            "✓",
            Some(("Undo", Action::Undo(id))),
        ),
        Outcome::Restored => (original, "Original name restored".into(), "↶", None),
        Outcome::Skipped(reason) => (original, reason.clone(), "–", None),
        Outcome::Failed(reason) => {
            let retry = state.snapshot.settings.active
                && naming::needs_name(&activity.source)
                && activity.source.parent().is_some_and(|parent| {
                    state
                        .snapshot
                        .settings
                        .folders
                        .iter()
                        .any(|path| path == parent)
                });
            (
                original,
                reason.clone(),
                "!",
                retry.then_some(("Retry", Action::Retry(id))),
            )
        }
    };
    let mut entry = row()
        .key(format!("activity-{id}"))
        .items_center()
        .gap(12.0)
        .px(15.0)
        .py(11.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], palette.border)
        .child(
            row()
                .size(36.0, 36.0)
                .center()
                .radius(8.0)
                .fill(palette.subtle)
                .child(label(marker, 17.0, 600.0, palette.accent_text)),
        )
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(3.0)
                .child(
                    label(&title, 14.0, 600.0, palette.ink)
                        .truncate_middle()
                        .help(title),
                )
                .child(label(&subtitle, 12.0, 400.0, palette.muted).wrap_anywhere()),
        );
    if let Some((caption, action)) = action {
        entry = entry.child(
            button(
                format!("activity-action-{id}"),
                caption,
                palette,
                false,
                !state.snapshot.blocked,
            )
            .on_press(move |state: &mut State| state.send(action.clone())),
        );
    }
    entry
}

fn activity_card(state: &State, palette: &Palette) -> El {
    let mut section = card(palette).key("history").child(
        label("Recent activity", 16.0, 650.0, palette.ink)
            .px(15.0)
            .py(15.0)
            .role("heading"),
    );
    if let Some(path) = &state.snapshot.processing {
        section = section.child(
            label(
                format!("Analyzing {}", file_name(path)),
                13.0,
                500.0,
                palette.accent_text,
            )
            .px(15.0)
            .py(12.0)
            .truncate_middle()
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.border),
        );
    } else if state.snapshot.settings.history.is_empty() {
        section = section.child(
            col()
                .w_full()
                .gap(5.0)
                .px(15.0)
                .py(22.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], palette.border)
                .child(label("No files renamed yet", 14.0, 600.0, palette.ink))
                .child(
                    label(
                        "New images and PDFs will appear here after processing.",
                        13.0,
                        400.0,
                        palette.muted,
                    )
                    .wrap(),
                ),
        );
    }
    section.children(
        state
            .snapshot
            .settings
            .history
            .iter()
            .map(|item| activity_row(item, state, palette)),
    )
}

fn brand(palette: &Palette) -> El {
    row()
        .gap(9.0)
        .items_center()
        .child(
            row()
                .size(29.0, 29.0)
                .center()
                .radius(8.0)
                .fill(palette.accent)
                .child(label("↓", 20.0, 650.0, palette.on_accent)),
        )
        .child(label(APP_NAME, 16.0, 680.0, palette.ink))
}

fn option(
    key: &str,
    title: &str,
    description: &str,
    checked: bool,
    enabled: bool,
    palette: &Palette,
) -> El {
    let track = if checked {
        palette.accent
    } else {
        palette.border
    };
    let thumb = if checked {
        palette.on_accent
    } else {
        palette.muted
    };
    row()
        .key(key)
        .w_full()
        .items_center()
        .gap(12.0)
        .padding(14.0)
        .role("switch")
        .label(title)
        .checked(checked)
        .focusable(enabled)
        .disabled(!enabled)
        .focus_ring(2.0, 1.0, palette.strong)
        .hover(palette.ink.alpha(0.04))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(4.0)
                .child(label(title, 14.0, 630.0, palette.ink))
                .child(label(description, 12.0, 440.0, palette.muted).wrap()),
        )
        .child(
            el().size(36.0, 21.0).radius(12.0).fill(track).child(
                el().size(15.0, 15.0)
                    .radius(8.0)
                    .fill(thumb)
                    .absolute(if checked { 18.0 } else { 3.0 }, 3.0),
            ),
        )
}

fn notices(state: &State, palette: &Palette) -> Vec<El> {
    [
        &state.dialog_error,
        &state.snapshot.message,
        &state.snapshot.folder_error,
    ]
    .into_iter()
    .flatten()
    .map(|message| {
        label(message, 13.0, 520.0, palette.warning)
            .wrap_anywhere()
            .padding(12.0)
            .radius(8.0)
            .fill(palette.warning.alpha(0.08))
            .role("alert")
    })
    .collect()
}

fn heading(title: &str, description: &str, palette: &Palette) -> El {
    col()
        .w_full()
        .gap(6.0)
        .child(
            label(title, 28.0, 700.0, palette.ink)
                .wrap()
                .role("heading"),
        )
        .child(label(description, 13.0, 430.0, palette.muted).wrap())
}

fn wizard(state: &State, palette: &Palette) -> El {
    let folders = state.setup_step == SetupStep::Folders;
    let can_start = !state.snapshot.settings.folders.is_empty();
    let mut body = col()
        .w_full()
        .gap(16.0)
        .child(label(
            if folders {
                "Setup · 1 of 2"
            } else {
                "Setup · 2 of 2"
            },
            12.0,
            600.0,
            palette.accent_text,
        ))
        .child(if folders {
            heading(
                "Choose watched folders",
                "Prudown names new images and PDFs with generic or scrambled filenames.",
                palette,
            )
        } else {
            heading(
                "Choose how Prudown starts",
                "You can change these preferences any time in Settings.",
                palette,
            )
        })
        .children(notices(state, palette));
    if folders {
        body = body.child(folder_card(state, palette));
    } else {
        body = body.child(
            card(palette)
                .child(
                    option(
                        "wizard-startup",
                        "Launch at login",
                        "Open Prudown in the tray when you sign in.",
                        state.setup_startup,
                        true,
                        palette,
                    )
                    .on_press(|state: &mut State| state.setup_startup = !state.setup_startup),
                )
                .child(
                    option(
                        "wizard-watch",
                        "Start watching now",
                        "Rename new images and PDFs with generic or scrambled names.",
                        can_start && state.setup_watch,
                        can_start,
                        palette,
                    )
                    .border_sides([1.0, 0.0, 0.0, 0.0], palette.border)
                    .on_press(|state: &mut State| {
                        if !state.snapshot.settings.folders.is_empty() {
                            state.setup_watch = !state.setup_watch;
                        }
                    }),
                ),
        );
    }
    let mut actions = row().w_full().gap(10.0).justify_end().items_center();
    if !folders {
        actions = actions.child(
            button("wizard-back", "Back", palette, false, true)
                .on_press(|state: &mut State| state.setup_step = SetupStep::Folders),
        );
    }
    let caption = if folders { "Continue" } else { "Finish setup" };
    body.child(actions.child(
        button("wizard-next", caption, palette, true, true).on_press(move |state: &mut State| {
            if folders {
                state.dialog_error = None;
                state.setup_step = SetupStep::Preferences;
            } else {
                state.send(Action::FinishSetup {
                    active: state.setup_watch,
                    startup: state.setup_startup,
                });
            }
        }),
    ))
}

fn update_card(state: &State, palette: &Palette) -> El {
    let update = &state.app_update;
    let busy = matches!(
        update.phase,
        UpdatePhase::Checking | UpdatePhase::Downloading
    );
    let enabled = state.updater.is_some();
    let (status, ink) = match &update.phase {
        UpdatePhase::Checking => ("Checking for updates…".into(), palette.muted),
        UpdatePhase::Downloading => (
            "Downloading and verifying the installer…".into(),
            palette.muted,
        ),
        UpdatePhase::Failed(error) => (error.clone(), palette.warning),
        UpdatePhase::Current => ("Prudown is up to date.".into(), palette.muted),
        UpdatePhase::Idle => match &update.release {
            Some(release) => (
                format!("Prudown {} is available.", release.version),
                palette.accent_text,
            ),
            None => (String::new(), palette.muted),
        },
    };
    let mut section = card(palette).key("updates").child(
        col()
            .gap(4.0)
            .padding(14.0)
            .child(label("Updates", 16.0, 650.0, palette.ink).role("heading"))
            .child(label(
                concat!("Installed version ", env!("CARGO_PKG_VERSION")),
                12.0,
                440.0,
                palette.muted,
            ))
            .children((!status.is_empty()).then(|| label(status, 13.0, 500.0, ink).wrap())),
    );
    if let Some(installer) = &update.installer {
        section = section.child(
            label(installer.instructions(), 13.0, 440.0, palette.muted)
                .px(14.0)
                .pb(10.0)
                .wrap(),
        );
    }
    let mut actions = row().gap(8.0).px(14.0).pb(14.0).child(
        button(
            "update-check",
            "Check now",
            palette,
            false,
            enabled && !busy,
        )
        .on_press(|state: &mut State| {
            state.request_update(updater::Request::Check, UpdatePhase::Checking)
        }),
    );
    if let Some(installer) = &update.installer {
        actions = actions.child(
            button("update-install", installer.action(), palette, true, !busy).on_press_tx(
                |state: &mut State, tx| {
                    if let Some(installer) = &state.app_update.installer {
                        match installer.open() {
                            Ok(true) => tx.quit(),
                            Ok(false) => state.app_update.phase = UpdatePhase::Idle,
                            Err(error) => {
                                state.app_update.phase = UpdatePhase::Failed(format!(
                                    "Could not open the installer. {error}"
                                ))
                            }
                        }
                    }
                },
            ),
        );
    } else if let Some(release) = &update.release {
        let (caption, asset) = match &release.asset {
            Some(asset) => ("Download update", Some(asset.clone())),
            None => ("View release", None),
        };
        let version = release.version.clone();
        let url = release.url.clone();
        actions = actions.child(
            button("update-download", caption, palette, true, !busy).on_press_tx(
                move |state: &mut State, tx| {
                    if let Some(asset) = &asset {
                        state.request_update(
                            updater::Request::Download(version.clone(), asset.clone()),
                            UpdatePhase::Downloading,
                        );
                    } else if let Err(error) = tx.open_url(&url) {
                        state.app_update.phase = UpdatePhase::Failed(format!(
                            "Could not open the release page. {error}"
                        ));
                    }
                },
            ),
        );
    }
    section.child(actions).child(
        option(
            "update-automatic",
            "Check for updates automatically",
            "Check GitHub for new releases while Prudown is running.",
            state.snapshot.settings.automatic_updates,
            enabled,
            palette,
        )
        .border_sides([1.0, 0.0, 0.0, 0.0], palette.border)
        .on_press(|state: &mut State| {
            state.send(Action::SetAutomaticUpdates(
                !state.snapshot.settings.automatic_updates,
            ))
        }),
    )
}

fn settings(state: &State, palette: &Palette) -> El {
    let mut startup_card = card(palette).child(
        option(
            "settings-startup",
            "Launch at login",
            "Open Prudown in the tray when you sign in.",
            state.snapshot.startup_enabled,
            true,
            palette,
        )
        .on_press(|state: &mut State| {
            state.send(Action::SetStartup(!state.snapshot.startup_enabled))
        }),
    );
    if let Some(error) = &state.snapshot.startup_error {
        startup_card = startup_card.child(
            label(
                format!("Could not read your launch-at-login setting: {error}"),
                12.0,
                500.0,
                palette.warning,
            )
            .px(14.0)
            .py(8.0)
            .wrap_anywhere(),
        );
    }
    let tray_help = if state.tray_available {
        "Closing the window keeps watching active. Use Quit Prudown to exit."
    } else {
        "Prudown stays in a regular window when a system tray is unavailable."
    };
    col()
        .w_full()
        .gap(16.0)
        .child(heading(
            "Settings",
            "Manage watched folders and how Prudown runs.",
            palette,
        ))
        .children(notices(state, palette))
        .child(update_card(state, palette))
        .child(startup_card)
        .child(folder_card(state, palette))
        .child(
            row()
                .gap(12.0)
                .items_center()
                .justify_between()
                .w_full()
                .child(
                    label(tray_help, 12.0, 430.0, palette.muted)
                        .grow(1.0)
                        .shrink()
                        .wrap(),
                )
                .child(
                    button("app-quit", "Quit Prudown", palette, false, true)
                        .on_press_tx(|_: &mut State, tx| tx.quit()),
                ),
        )
}

fn navigation(state: &State, palette: &Palette) -> El {
    row()
        .w_full()
        .h(58.0)
        .px(22.0)
        .gap(12.0)
        .items_center()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.border)
        .child(brand(palette))
        .children(
            (state.ready && state.snapshot.settings.setup_complete && !state.snapshot.blocked)
                .then(|| {
                    row().items_center().gap(8.0).children(
                        [
                            (Page::Activity, "Activity", "nav-activity"),
                            (Page::Settings, "Settings", "nav-settings"),
                        ]
                        .map(|(page, title, key)| {
                            button(key, title, palette, state.page == page, true).on_press(
                                move |state: &mut State| {
                                    state.dialog_error = None;
                                    state.page = page;
                                },
                            )
                        }),
                    )
                }),
        )
}

fn view(state: &State, _: &mut Cx<State>) -> El {
    let palette = Palette::new();
    let (scroll_key, content) = if !state.ready || state.snapshot.blocked {
        (
            "status-scroll",
            col()
                .w_full()
                .gap(16.0)
                .child(status(state, &palette))
                .children(notices(state, &palette)),
        )
    } else if !state.snapshot.settings.setup_complete {
        let key = match state.setup_step {
            SetupStep::Folders => "wizard-folders-scroll",
            SetupStep::Preferences => "wizard-preferences-scroll",
        };
        (key, wizard(state, &palette))
    } else if state.page == Page::Settings {
        ("settings-scroll", settings(state, &palette))
    } else {
        (
            "activity-scroll",
            col()
                .w_full()
                .gap(16.0)
                .child(heading(
                    "File activity",
                    "Automatic file naming with on-device Mirage.",
                    &palette,
                ))
                .child(status(state, &palette))
                .children(notices(state, &palette))
                .children(state.app_update.release.as_ref().map(|release| {
                    let title = format!("Prudown {} is available", release.version);
                    row()
                        .gap(12.0)
                        .items_center()
                        .justify_between()
                        .child(
                            label(title, 14.0, 600.0, palette.accent_text)
                                .shrink()
                                .wrap(),
                        )
                        .child(
                            button("activity-update", "View update", &palette, false, true)
                                .on_press(|state: &mut State| state.page = Page::Settings),
                        )
                }))
                .child(activity_card(state, &palette)),
        )
    };
    col()
        .w_full()
        .h_full()
        .fill(palette.canvas)
        .child(navigation(state, &palette))
        .child(
            col()
                .key(scroll_key)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(content.max_w(760.0).padding(22.0)),
        )
}

fn main() {
    rune::set_app_id(APP_ID);
    let background = rune::extra_args()
        .iter()
        .any(|arg| arg == startup::BACKGROUND_ARG);
    let mut app = App::new(AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        min_size: Some((460.0, 390.0)),
        scenes: &[
            ("preferences", |state| {
                state.setup_step = SetupStep::Preferences
            }),
            ("activity", |state| {
                state.snapshot.settings.setup_complete = true;
            }),
            ("settings", |state| {
                state.snapshot.settings.setup_complete = true;
                state.page = Page::Settings;
                state.tray_available = true;
            }),
        ],
        ..AppSpec::new(APP_NAME, (640.0, 530.0), State::default, view)
    })
    .chrome(Chrome {
        full_size_content: false,
        ..Chrome::DEFAULT
    })
    .keep_running()
    .release_gpu_when_closed()
    .on_close(close_window);
    if cfg!(target_os = "macos") {
        app = app.accessory().standard_menus();
    }
    if background {
        app = app.windowless();
    }
    let handle = app.handle();
    #[cfg(target_os = "linux")]
    let _registration = if !rune::is_headless() {
        let registration = activation::register(handle.clone(), background);
        if matches!(registration, activation::Registration::Existing) {
            return;
        }
        Some(registration)
    } else {
        None
    };
    app.init(move || State {
        handle: Some(handle),
        background,
        ..State::default()
    })
    .run();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(runtime: &mut rune::Runtime<State>, key: &str) {
        for _ in 0..24 {
            runtime.frame(1.0 / 60.0);
        }
        let (x, y) = runtime
            .find(key)
            .unwrap_or_else(|| panic!("Missing control {key}"));
        runtime.pointer_move(x, y);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        for _ in 0..24 {
            runtime.frame(1.0 / 60.0);
        }
    }

    #[test]
    fn startup_can_be_selected_in_the_wizard_and_disabled_in_settings() {
        let (sender, actions) = mpsc::channel();
        let state = State {
            ready: true,
            sender: Some(sender),
            ..State::default()
        };
        let mut runtime =
            rune::Runtime::new(state, view, (640.0, 530.0), rune::Env::new(true, 1.0));

        click(&mut runtime, "wizard-next");
        assert_eq!(runtime.state.setup_step, SetupStep::Preferences);
        click(&mut runtime, "wizard-startup");
        assert!(runtime.state.setup_startup);
        click(&mut runtime, "wizard-next");
        assert!(matches!(
            actions.try_recv(),
            Ok(Action::FinishSetup { startup: true, .. })
        ));

        let mut state = State {
            ready: true,
            sender: runtime.state.sender.take(),
            ..State::default()
        };
        state.snapshot.settings.setup_complete = true;
        state.snapshot.startup_enabled = true;
        let mut runtime =
            rune::Runtime::new(state, view, (640.0, 530.0), rune::Env::new(true, 1.0));
        click(&mut runtime, "nav-settings");
        click(&mut runtime, "settings-startup");
        assert!(matches!(actions.try_recv(), Ok(Action::SetStartup(false))));
    }

    #[test]
    fn settings_can_request_a_check_and_disable_automatic_checks() {
        let (sender, actions) = mpsc::channel();
        let (worker, requests) = mpsc::channel();
        let (_publish, events) = mpsc::channel();
        let mut state = State {
            ready: true,
            page: Page::Settings,
            sender: Some(sender),
            updater: Some((worker, events)),
            ..State::default()
        };
        state.snapshot.settings.setup_complete = true;
        let mut runtime =
            rune::Runtime::new(state, view, (640.0, 530.0), rune::Env::new(true, 1.0));

        click(&mut runtime, "update-check");
        assert!(matches!(requests.try_recv(), Ok(updater::Request::Check)));
        assert!(matches!(
            runtime.state.app_update.phase,
            UpdatePhase::Checking
        ));
        click(&mut runtime, "update-automatic");
        assert!(matches!(
            actions.try_recv(),
            Ok(Action::SetAutomaticUpdates(false))
        ));
    }
}
