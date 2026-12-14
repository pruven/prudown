//! Per-user launch-at-login registration. This only writes when the user enables or disables it.

use std::io;

pub const BACKGROUND_ARG: &str = "--background";

#[cfg(unix)]
fn entry() -> io::Result<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    let path = dirs::config_dir().map(|path| path.join("autostart/io.prudown.Prudown.desktop"));
    #[cfg(target_os = "macos")]
    let path =
        dirs::home_dir().map(|path| path.join("Library/LaunchAgents/io.prudown.Prudown.plist"));
    path.ok_or_else(|| io::Error::other("Could not locate the login items folder"))
}

#[cfg(unix)]
pub fn enabled() -> io::Result<bool> {
    entry()?.try_exists()
}

#[cfg(unix)]
pub fn set(wanted: bool) -> io::Result<()> {
    write_entry(&entry()?, &std::env::current_exe()?, wanted)
}

#[cfg(unix)]
fn write_entry(
    path: &std::path::Path,
    executable: &std::path::Path,
    wanted: bool,
) -> io::Result<()> {
    use std::{fs, io::Write};

    if !wanted {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
    }
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing login items folder"))?;
    let executable = executable
        .to_str()
        .ok_or_else(|| io::Error::other("The app's path must be Unicode to launch at login"))?;
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    write_registration(&mut file, executable)?;
    file.flush()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn write_registration(target: &mut impl io::Write, executable: &str) -> io::Result<()> {
    if executable.chars().any(char::is_control) {
        return Err(io::Error::other(
            "The app's path contains a control character",
        ));
    }
    // Exec has an argument quoting layer and a desktop-entry string escaping layer.
    let mut escaped = String::new();
    for character in executable.chars() {
        match character {
            '%' => escaped.push_str("%%"),
            '\\' => escaped.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                escaped.push_str("\\\\");
                escaped.push(character);
            }
            _ => escaped.push(character),
        }
    }
    write!(
        target,
        "[Desktop Entry]\nType=Application\nName=Prudown\nExec=\"{escaped}\" {BACKGROUND_ARG}\n"
    )
}

#[cfg(target_os = "macos")]
fn write_registration(target: &mut impl io::Write, executable: &str) -> io::Result<()> {
    use plist::{Dictionary, Value};

    let fields: Dictionary = [
        ("Label", Value::String(crate::APP_ID.into())),
        (
            "ProgramArguments",
            Value::Array(vec![
                Value::String(executable.into()),
                Value::String(BACKGROUND_ARG.into()),
            ]),
        ),
        ("RunAtLoad", Value::Boolean(true)),
        ("LimitLoadToSessionType", Value::String("Aqua".into())),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect();
    Value::Dictionary(fields)
        .to_writer_xml(target)
        .map_err(io::Error::other)
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
pub fn enabled() -> io::Result<bool> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let user = RegKey::predef(HKEY_CURRENT_USER);
    match user
        .open_subkey(RUN_KEY)
        .and_then(|key| key.get_raw_value("Prudown"))
    {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
pub fn set(wanted: bool) -> io::Result<()> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_SET_VALUE},
    };

    let user = RegKey::predef(HKEY_CURRENT_USER);
    if !wanted {
        return match user
            .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
            .and_then(|key| key.delete_value("Prudown"))
        {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
    }
    let executable = std::env::current_exe()?;
    let executable = executable
        .to_str()
        .ok_or_else(|| io::Error::other("The app's path must be Unicode to launch at login"))?;
    let command = format!("\"{executable}\" {BACKGROUND_ARG}");
    if command.encode_utf16().count() > 260 {
        return Err(io::Error::other(
            "The app's path is too long for Windows startup. Move it to a shorter path.",
        ));
    }
    let (key, _) = user.create_subkey(RUN_KEY)?;
    key.set_value("Prudown", &command)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn registers_and_removes_a_quoted_startup_command() {
        let directory = tempfile::tempdir().unwrap();
        let entry = directory.path().join("autostart/prudown.desktop");
        let executable = std::path::Path::new("/opt/100% green/Prudown");
        write_entry(&entry, executable, true).unwrap();
        let content = std::fs::read_to_string(&entry).unwrap();
        assert!(content.contains("Exec=\"/opt/100%% green/Prudown\" --background\n"));
        write_entry(&entry, executable, false).unwrap();
        write_entry(&entry, executable, false).unwrap();
        assert!(!entry.exists());
    }
}
