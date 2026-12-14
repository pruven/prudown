//! Reopen the existing window when a Linux desktop launcher starts Prudown again.

use crate::{APP_ID, State};
use rune::AppHandle;
use std::{collections::HashMap, time::Duration};
use zbus::{Connection, Proxy, Variant};

const PATH: &str = "/io/prudown/Prudown";
const INTERFACE: &str = "org.freedesktop.Application";

struct Application(AppHandle<State>);

#[zbus::interface(name = "org.freedesktop.Application")]
impl Application {
    fn activate(&self, platform_data: HashMap<&str, Variant<'_>>) {
        let token = ["activation-token", "desktop-startup-id"]
            .into_iter()
            .find_map(|key| {
                platform_data
                    .get(key)
                    .and_then(|value| <&str>::try_from(value).ok())
            });
        if let Some(token) = token {
            self.0.activate(token);
        } else {
            self.0.open();
        }
    }
}

pub enum Registration {
    Existing,
    Primary {
        _connection: Connection,
        _runtime: tokio::runtime::Runtime,
    },
    Unavailable,
}

pub fn register(handle: AppHandle<State>, background: bool) -> Registration {
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(1)
        .build()
    else {
        return Registration::Unavailable;
    };
    let result = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(1), async {
            let result = zbus::connection::Builder::session()
                .serve_at(PATH, Application(handle))
                .allow_name_replacements(false)
                .replace_existing_names(false)
                .name(APP_ID)
                .build()
                .await;
            match result {
                Ok(connection) => Ok(Some(connection)),
                Err(zbus::Error::NameTaken) => {
                    if !background {
                        let connection = Connection::session().await?;
                        let proxy = Proxy::new(&connection, APP_ID, PATH, INTERFACE).await?;
                        let mut platform_data = HashMap::new();
                        if let Ok(token) = std::env::var("XDG_ACTIVATION_TOKEN") {
                            platform_data.insert("activation-token", Variant::from(token));
                        } else if let Ok(id) = std::env::var("DESKTOP_STARTUP_ID") {
                            platform_data.insert("desktop-startup-id", Variant::from(id));
                        }
                        proxy
                            .call::<_, _, ()>("Activate", &(platform_data,))
                            .await?;
                    }
                    Ok(None)
                }
                Err(error) => Err(error),
            }
        })
        .await
    });
    match result {
        Ok(Ok(Some(connection))) => Registration::Primary {
            _connection: connection,
            _runtime: runtime,
        },
        Ok(Ok(None)) => Registration::Existing,
        _ => Registration::Unavailable,
    }
}
