use serde::Deserialize;
use std::{
    env, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "pdf" | "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff"
            )
        })
}

/// Prefer leaving an uncertain name alone over replacing a descriptive filename.
pub fn needs_name(path: &Path) -> bool {
    let Some(original) = path.file_stem().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = original.to_ascii_lowercase();
    let tokens: Vec<_> = name
        .split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let compact = tokens.concat();
    let base = compact.trim_end_matches(|character: char| character.is_ascii_digit());
    if matches!(
        base,
        "untitled"
            | "untitleddocument"
            | "untitledimage"
            | "unnamed"
            | "noname"
            | "unknown"
            | "download"
            | "document"
            | "image"
            | "photo"
            | "picture"
            | "file"
            | "scan"
            | "newdocument"
            | "newimage"
    ) {
        return true;
    }
    if compact.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    for prefix in ["img", "dsc", "dscn", "pxl", "dcim", "screenshot"] {
        if let Some(suffix) = compact.strip_prefix(prefix)
            && suffix.len() >= 3
            && (suffix.bytes().all(|byte| byte.is_ascii_digit())
                || (prefix == "screenshot"
                    && suffix
                        .replace("at", "")
                        .bytes()
                        .all(|byte| byte.is_ascii_digit())))
        {
            return true;
        }
    }
    // Browsers may append a copy number with or without a space.
    let identifier = name
        .rsplit_once('(')
        .and_then(|(base, suffix)| {
            let number = suffix.strip_suffix(')')?;
            (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| base.trim_end())
        })
        .unwrap_or(&name);
    let hex: String = identifier
        .chars()
        .filter(|&character| character != '-')
        .collect();
    if hex.len() >= 16 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return true;
    }
    if looks_like_keyboard_mash(identifier.as_bytes()) {
        return true;
    }
    // Require frequent letter/digit transitions and short letter runs. Longer
    // runs may be words, even when several numbers are embedded in the title.
    // Leave those uncertain names alone rather than risk replacing a useful name.
    let bytes = identifier.as_bytes();
    let digits = bytes.iter().filter(|byte| byte.is_ascii_digit()).count();
    let letters = bytes
        .iter()
        .filter(|byte| byte.is_ascii_alphabetic())
        .count();
    identifier.len() >= 16
        && digits >= 3
        && letters >= 5
        && bytes.iter().all(|byte| byte.is_ascii_alphanumeric())
        && bytes
            .split(|byte| byte.is_ascii_digit())
            .all(|run| run.len() <= 2)
        && bytes
            .windows(2)
            .filter(|pair| pair[0].is_ascii_digit() != pair[1].is_ascii_digit())
            .count()
            >= 6
}

fn looks_like_keyboard_mash(name: &[u8]) -> bool {
    // A repeated sequence confined to four neighboring keys is a stronger
    // signal than an unfamiliar word or a name with few distinct letters.
    name.len() >= 8
        && [b"qwertyuiop".as_slice(), b"asdfghjkl", b"zxcvbnm"]
            .iter()
            .flat_map(|row| row.windows(4))
            .any(|keys| name.iter().all(|key| keys.contains(key)))
        && name
            .windows(3)
            .enumerate()
            .any(|(index, sequence)| name[index + 3..].windows(3).any(|later| later == sequence))
}

pub fn stem(suggestion: &str) -> Option<String> {
    let mut name = String::new();
    let mut separator = false;
    for character in suggestion.chars().flat_map(char::to_lowercase) {
        if !character.is_alphanumeric() {
            separator = true;
            continue;
        }
        if name.len() + usize::from(separator) + character.len_utf8() > 80 {
            break;
        }
        if separator && !name.is_empty() {
            name.push('-');
        }
        name.push(character);
        separator = false;
    }
    if name.is_empty() {
        return None;
    }
    if matches!(
        name.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "com¹"
            | "com²"
            | "com³"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
            | "lpt¹"
            | "lpt²"
            | "lpt³"
    ) {
        name.insert_str(0, "file-");
    }
    Some(name)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Suggestion {
    Name { name: String },
    Error { error: String },
}

fn interpreters() -> Vec<PathBuf> {
    if let Some(python) = env::var_os("PRUDOWN_PYTHON") {
        return vec![python.into()];
    }
    let relative = if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    };
    let mut candidates = Vec::new();
    if let Ok(executable) = env::current_exe()
        && let Some(directory) = executable.parent()
    {
        candidates.push(directory.join(relative));
        // Cargo's usual target/debug or target/release layout.
        if let Some(target) = directory.parent()
            && target.file_name().is_some_and(|name| name == "target")
            && let Some(project) = target.parent()
        {
            candidates.push(project.join(relative));
        }
    }
    let names = if cfg!(windows) {
        ["python.exe", "py.exe"]
    } else {
        ["python3", "python"]
    };
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path).filter(|path| path.is_absolute()) {
            candidates.extend(names.map(|name| directory.join(name)));
        }
    }
    candidates.retain(|path| path.is_file());
    candidates
}

fn bundled_worker(executable: &Path) -> Option<PathBuf> {
    let directory = executable.parent()?;
    let directory =
        if cfg!(target_os = "macos") && directory.file_name().is_some_and(|name| name == "MacOS") {
            directory.parent()?.join("Resources")
        } else {
            directory.to_owned()
        };
    let filename = if cfg!(windows) {
        "prudown-mirage.exe"
    } else {
        "prudown-mirage"
    };
    Some(directory.join("mirage-worker").join(filename))
}

fn commands() -> Vec<Command> {
    if let Some(worker) = env::current_exe().ok().as_deref().and_then(bundled_worker)
        && worker.parent().is_some_and(Path::is_dir)
    {
        return vec![Command::new(worker)];
    }
    interpreters()
        .into_iter()
        .map(|interpreter| {
            let mut command = Command::new(interpreter);
            command.args(["-I", "-c", include_str!("mirage.py")]);
            command
        })
        .collect()
}

pub fn suggest(path: &Path) -> Result<Option<String>, String> {
    // Use a temporary file for the small response so a subprocess can never block on a full pipe.
    let response = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
    let mut child = None;
    for mut command in commands() {
        command.arg(path);
        command.stdin(Stdio::null()).stderr(Stdio::null());
        command.stdout(response.reopen().map_err(|error| error.to_string())?);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        match command.spawn() {
            Ok(process) => {
                child = Some(process);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Could not start the Mirage worker: {error}")),
        }
    }
    let Some(mut child) = child else {
        return Err("The Mirage worker could not be found. Reinstall Prudown or set up Python for a source build.".into());
    };
    let deadline = Instant::now() + Duration::from_secs(180);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(error) => error.to_string(),
                    _ => "Mirage timed out. If this is the first run, check your connection and retry.".into(),
                });
            }
        }
    };
    if !status.success() {
        return Err(format!("The Mirage process exited early ({status})."));
    }
    let text = std::fs::read_to_string(response.path()).map_err(|error| error.to_string())?;
    match serde_json::from_str(&text) {
        Ok(Suggestion::Name { name }) => Ok(stem(&name)),
        Ok(Suggestion::Error { error }) => Err(error),
        Err(error) => Err(format!("Could not read the Mirage response: {error}")),
    }
}

pub fn rename_unique(source: &Path, stem: &str) -> io::Result<Option<PathBuf>> {
    let extension = source.extension().unwrap_or_default().to_string_lossy();
    for number in 1..=10_000 {
        let file = if number == 1 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem}-{number}.{extension}")
        };
        if source
            .file_name()
            .is_some_and(|original| original.eq_ignore_ascii_case(&file))
        {
            return Ok(None);
        }
        let target = source.with_file_name(file);
        match rename_no_replace(source, &target) {
            Ok(()) => return Ok(Some(target)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "All filename suffixes are in use",
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn rename_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, source, CWD, target, RenameFlags::NOREPLACE).map_err(Into::into)
}

#[cfg(windows)]
pub fn rename_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;

    let source: Vec<u16> = source.as_os_str().encode_wide().chain([0]).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
    // Both strings are NUL-terminated. MoveFileW fails if the destination already exists.
    if unsafe { MoveFileW(source.as_ptr(), target.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_generic_or_generated_names_need_replacing() {
        for name in [
            "Untitled.pdf",
            "Untitled document (2).PDF",
            "download (1).png",
            "image.jpg",
            "image(1).jpg",
            "image12.jpg",
            "asdafasdafa.jpg",
            "ASDAFASDAFA (2).JPG",
            "qwerqwer(3).png",
            "IMG_313.png",
            "DSC_0042.JPG",
            "PXL_20261215_123456789.jpg",
            "Screenshot 2026-12-15 at 10.42.13.png",
            "123456789.pdf",
            "550e8400-e29b-41d4-a716-446655440000.pdf",
            "d41d8cd98f00b204e9800998ecf8427e (1).png",
            "a8Z3k9M2p7Q4r6T1.jpg",
        ] {
            assert!(needs_name(Path::new(name)), "should rename {name}");
        }
        for name in [
            "annual-report-2026.pdf",
            "family holiday.jpg",
            "invoice123456789.pdf",
            "Document review.pdf",
            "download instructions.pdf",
            "IMG_garden.jpg",
            "photo-of-cat.png",
            "2026-12-15-meeting-notes.pdf",
            "café menu.png",
            "RustProgramming2026.pdf",
            "chapter1section2page3notes4.pdf",
            "part1item2code3name4.pdf",
            "cat1dog2fox3owl4.pdf",
            "architecture.pdf",
            "cascades.jpg",
            "cascades(1).jpg",
            "asdf.jpg",
            "asdfa reference.jpg",
            "ABC.pdf",
            "550e8400-e29b-41d4-a716-446655440000 (signed).pdf",
        ] {
            assert!(!needs_name(Path::new(name)), "should preserve {name}");
        }
    }

    #[test]
    fn model_text_cannot_escape_the_folder_or_create_reserved_names() {
        assert_eq!(
            stem("../Red Bicycle: front?"),
            Some("red-bicycle-front".into())
        );
        assert_eq!(stem("CON"), Some("file-con".into()));
        assert_eq!(stem(".. / ?"), None);
        assert!(stem(&"é".repeat(100)).unwrap().len() <= 80);
    }

    #[test]
    fn collisions_preserve_files_and_extension() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("camera.JPG");
        let existing = folder.path().join("red-bicycle.JPG");
        std::fs::write(&source, "new").unwrap();
        std::fs::write(&existing, "existing").unwrap();
        let target = rename_unique(&source, "red-bicycle").unwrap().unwrap();
        assert_eq!(target.file_name().unwrap(), "red-bicycle-2.JPG");
        assert_eq!(std::fs::read_to_string(existing).unwrap(), "existing");
        assert_eq!(std::fs::read_to_string(target).unwrap(), "new");
    }
}
