use crate::{APP_ID, APP_NAME};

#[derive(Clone, Copy)]
pub enum Command {
    Open,
    Settings,
    ToggleWatching,
    Quit,
}

fn menu_command(id: &str) -> Option<Command> {
    match id {
        "open" => Some(Command::Open),
        "settings" => Some(Command::Settings),
        "watch" => Some(Command::ToggleWatching),
        "quit" => Some(Command::Quit),
        _ => None,
    }
}

const SIZE: u32 = 32;

fn icon_pixels(template: bool) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE as i32 {
        for x in 0..SIZE as i32 {
            let dx = (x - 15).abs();
            let arrow = (dx <= 1 && (6..=19).contains(&y))
                || ((14..=22).contains(&y) && (dx - (21 - y)).abs() <= 1);
            let base = (7..=23).contains(&x) && (24..=26).contains(&y);
            let background = (2..=29).contains(&x)
                && (2..=29).contains(&y)
                && ((5..=26).contains(&x) || (5..=26).contains(&y));
            let pixel = if arrow || base {
                if template {
                    [0, 0, 0, 255]
                } else {
                    [16, 24, 20, 255]
                }
            } else if !template && background {
                [169, 239, 199, 255]
            } else {
                [0, 0, 0, 0]
            };
            pixels.extend(pixel);
        }
    }
    pixels
}

fn watch_label(active: bool) -> &'static str {
    if active {
        "Pause watching"
    } else {
        "Resume watching"
    }
}

fn tooltip(active: bool) -> &'static str {
    if active {
        "Prudown · Watching"
    } else {
        "Prudown · Paused"
    }
}

#[cfg(not(target_os = "macos"))]
pub struct Tray(rune::Tray);

#[cfg(not(target_os = "macos"))]
impl Tray {
    pub fn new(
        on_event: impl Fn(Command, Option<String>) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        use rune::{TrayEvent, TrayIcon, TraySpec};
        let spec = TraySpec::new(
            APP_ID,
            APP_NAME,
            TrayIcon::rgba(SIZE, SIZE, icon_pixels(false)),
        )
        .menu(menu(false, false))
        .tooltip(tooltip(false));
        rune::Tray::new(spec, move |event| match event {
            TrayEvent::Activate { token } => on_event(Command::Open, token),
            TrayEvent::Menu(id) => {
                if let Some(command) = menu_command(&id) {
                    on_event(command, None);
                }
            }
            _ => {}
        })
        .map(Self)
        .map_err(|error| error.to_string())
    }

    pub fn update(&self, active: bool, can_watch: bool) {
        self.0.set_menu(menu(active, can_watch));
        self.0.set_tooltip(tooltip(active));
    }
}

#[cfg(not(target_os = "macos"))]
fn menu(active: bool, can_watch: bool) -> Vec<rune::TrayItem> {
    use rune::TrayItem;
    vec![
        TrayItem::action("open", "Open Prudown"),
        TrayItem::action("settings", "Settings…"),
        TrayItem::action("watch", watch_label(active)).enabled(can_watch),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit Prudown"),
    ]
}

#[cfg(target_os = "macos")]
pub struct Tray {
    icon: tray_icon::TrayIcon,
    watch_item: tray_icon::menu::MenuItem,
}

#[cfg(target_os = "macos")]
impl Tray {
    pub fn new(
        on_event: impl Fn(Command, Option<String>) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        use tray_icon::{
            Icon, TrayIconBuilder,
            menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
        };

        let menu = Menu::new();
        let open = MenuItem::with_id("open", "Open Prudown", true, None);
        let settings = MenuItem::with_id("settings", "Settings…", true, None);
        let watch_item = MenuItem::with_id("watch", watch_label(false), false, None);
        let quit = MenuItem::with_id("quit", "Quit Prudown", true, None);
        menu.append_items(&[
            &open,
            &settings,
            &watch_item,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|error| error.to_string())?;
        let icon =
            Icon::from_rgba(icon_pixels(true), SIZE, SIZE).map_err(|error| error.to_string())?;
        let icon = TrayIconBuilder::new()
            .with_id(APP_ID)
            .with_menu(Box::new(menu))
            .with_tooltip(APP_NAME)
            .with_icon_templated(icon)
            .build()
            .map_err(|error| error.to_string())?;
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            if let Some(command) = menu_command(event.id().as_ref()) {
                on_event(command, None);
            }
        })));
        Ok(Self { icon, watch_item })
    }

    pub fn update(&self, active: bool, can_watch: bool) {
        self.watch_item.set_text(watch_label(active));
        self.watch_item.set_enabled(can_watch);
        let _ = self.icon.set_tooltip(Some(tooltip(active)));
    }
}

#[cfg(target_os = "linux")]
pub fn host_available() -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_millis(350), async {
            let connection = zbus::Connection::session().await?;
            let proxy = zbus::Proxy::new(
                &connection,
                "org.kde.StatusNotifierWatcher",
                "/StatusNotifierWatcher",
                "org.kde.StatusNotifierWatcher",
            )
            .await?;
            proxy
                .get_property::<bool>("IsStatusNotifierHostRegistered")
                .await
        })
        .await
        .is_ok_and(|result| result.unwrap_or(false))
    })
}

#[cfg(not(target_os = "linux"))]
pub fn host_available() -> bool {
    true
}
