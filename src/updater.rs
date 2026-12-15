use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    io::{self, Read, Write},
    path::PathBuf,
    process::Command,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};

const RELEASES: &str = "https://github.com/pruven/prudown/releases";
const LATEST: &str = "https://api.github.com/repos/pruven/prudown/releases/latest";
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_INSTALLER_SIZE: u64 = 1024 * 1024 * 1024;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Arch,
    Deb(&'static str),
    Mac,
    Windows,
}

impl Format {
    fn asset_name(self, version: &Version) -> String {
        match self {
            Self::Arch => format!("prudown-{version}-1-x86_64.pkg.tar.zst"),
            Self::Deb(arch) => format!("prudown_{version}_{arch}.deb"),
            Self::Mac => format!("Prudown-{version}-macos-arm64.dmg"),
            Self::Windows => format!("Prudown-{version}-windows-x64.exe"),
        }
    }

    fn cache_name(self) -> &'static str {
        match self {
            Self::Arch => "prudown-update.pkg.tar.zst",
            Self::Deb(_) => "prudown-update.deb",
            Self::Mac => "Prudown-update.dmg",
            Self::Windows => "Prudown-update.exe",
        }
    }
}

fn installed_format() -> Option<Format> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some(Format::Windows),
        ("macos", "aarch64") => Some(Format::Mac),
        ("linux", arch) => {
            // Both packages use the same path. Ask the package databases which owns it.
            let exe = std::env::current_exe().ok()?;
            if exe != std::path::Path::new("/usr/lib/prudown/prudown") {
                return None;
            }
            let owns = |manager: &str, flag: &str| {
                Command::new(manager)
                    .arg(flag)
                    .arg(&exe)
                    .output()
                    .is_ok_and(|output| output.status.success())
            };
            if arch == "x86_64" && owns("pacman", "-Qo") {
                Some(Format::Arch)
            } else if owns("dpkg-query", "-S") {
                match arch {
                    "x86_64" => Some(Format::Deb("amd64")),
                    "aarch64" => Some(Format::Deb("arm64")),
                    _ => None,
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
}

pub struct Release {
    pub version: Version,
    pub url: String,
    pub asset: Option<Asset>,
}

#[derive(Clone)]
pub struct Asset {
    format: Format,
    url: String,
    size: u64,
    sha256: String,
}

impl GitHubRelease {
    fn newer_than(self, current: &Version, format: Option<Format>) -> Result<Option<Release>> {
        if self.draft || self.prerelease {
            return Ok(None);
        }
        let version = self
            .tag_name
            .strip_prefix('v')
            .ok_or("The latest release tag must start with v")?
            .parse::<Version>()?;
        if !version.pre.is_empty() || version.cmp_precedence(current).is_le() {
            return Ok(None);
        }
        let asset = format.and_then(|format| {
            let name = format.asset_name(&version);
            let asset = self.assets.into_iter().find(|asset| {
                asset.name == name
                    && asset.state == "uploaded"
                    && (1..=MAX_INSTALLER_SIZE).contains(&asset.size)
            })?;
            let sha256 = asset.digest?.strip_prefix("sha256:")?.to_ascii_lowercase();
            if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            Some(Asset {
                format,
                url: format!("{RELEASES}/download/v{version}/{name}"),
                size: asset.size,
                sha256,
            })
        });
        Ok(Some(Release {
            url: format!("{RELEASES}/tag/v{version}"),
            version,
            asset,
        }))
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .user_agent(concat!("Prudown/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn check() -> Result<Option<Release>> {
    let mut response = agent(Duration::from_secs(30))
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .call()?;
    let body = response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_vec()?;
    let release: GitHubRelease = serde_json::from_slice(&body)?;
    let current = env!("CARGO_PKG_VERSION").parse()?;
    release.newer_than(&current, installed_format())
}

pub struct Installer {
    path: PathBuf,
    format: Format,
}

impl Installer {
    pub fn action(&self) -> &'static str {
        match self.format {
            Format::Arch | Format::Deb(_) => "Open download folder",
            Format::Mac => "Open disk image",
            Format::Windows => "Run installer",
        }
    }

    pub fn instructions(&self) -> &'static str {
        match self.format {
            Format::Arch => {
                "Quit Prudown, then install the package with pacman and reopen Prudown."
            }
            Format::Deb(_) => "Quit Prudown, then install the package with apt and reopen Prudown.",
            Format::Mac => "Quit Prudown before replacing it in Applications.",
            Format::Windows => "Prudown will close when the installer starts.",
        }
    }

    pub fn open(&self) -> io::Result<bool> {
        match self.format {
            Format::Windows => {
                Command::new(&self.path).spawn()?;
                Ok(true)
            }
            Format::Mac => {
                Command::new("open").arg(&self.path).spawn()?;
                Ok(false)
            }
            Format::Arch | Format::Deb(_) => {
                let folder = self.path.parent().expect("installer has a cache directory");
                Command::new("xdg-open").arg(folder).spawn()?;
                Ok(false)
            }
        }
    }
}

fn write_verified(
    mut source: impl Read,
    mut target: impl Write,
    size: u64,
    sha256: &str,
) -> io::Result<()> {
    let mut received = 0;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let length = source.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        received += length as u64;
        if received > size {
            return Err(io::Error::other("The installer is larger than expected."));
        }
        hash.update(&buffer[..length]);
        target.write_all(&buffer[..length])?;
    }
    if received != size || format!("{:x}", hash.finalize()) != sha256 {
        return Err(io::Error::other(
            "The installer failed its integrity check.",
        ));
    }
    Ok(())
}

fn download(asset: Asset) -> Result<Installer> {
    let directory = dirs::cache_dir()
        .ok_or("Could not locate the system cache folder")?
        .join("prudown")
        .join("updates");
    std::fs::create_dir_all(&directory)?;
    let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
    let mut response = agent(Duration::from_secs(30 * 60)).get(&asset.url).call()?;
    write_verified(
        response.body_mut().as_reader(),
        staged.as_file_mut(),
        asset.size,
        &asset.sha256,
    )?;
    staged.as_file().sync_all()?;
    let path = directory.join(asset.format.cache_name());
    staged.persist(&path)?;
    Ok(Installer {
        path,
        format: asset.format,
    })
}

pub enum Request {
    SetAutomatic(bool),
    Check,
    Download(Version, Asset),
}

pub enum Event {
    Checking,
    Checked(std::result::Result<Option<Release>, String>),
    Downloaded(Version, std::result::Result<Installer, String>),
}

pub fn start(wake: rune::Waker) -> (Sender<Request>, Receiver<Event>) {
    let (commands, inbox) = mpsc::channel();
    let (publish, updates) = mpsc::channel();
    thread::spawn(move || {
        let mut automatic = false;
        let publish = |event| {
            if publish.send(event).is_ok() {
                wake();
            }
        };
        let check = || {
            publish(Event::Checking);
            publish(Event::Checked(check().map_err(|error| error.to_string())));
        };
        loop {
            let request = if automatic {
                inbox.recv_timeout(CHECK_INTERVAL)
            } else {
                inbox.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match request {
                Ok(Request::SetAutomatic(enabled)) => {
                    if enabled && !automatic {
                        check();
                    }
                    automatic = enabled;
                }
                Ok(Request::Check) | Err(RecvTimeoutError::Timeout) => check(),
                Ok(Request::Download(version, asset)) => {
                    publish(Event::Downloaded(
                        version,
                        download(asset).map_err(|error| error.to_string()),
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    (commands, updates)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, filename: &str, digest: Option<&str>) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            assets: vec![GitHubAsset {
                name: filename.into(),
                state: "uploaded".into(),
                size: 100,
                digest: digest.map(str::to_owned),
            }],
        }
    }

    #[test]
    fn selects_the_newer_stable_release_and_matching_verified_package() {
        let current = Version::new(0, 9, 0);
        let filename = "prudown_0.10.0_amd64.deb";
        let digest = format!("sha256:{}", "a".repeat(64));
        let deb = Some(Format::Deb("amd64"));

        let update = release("v0.10.0", filename, Some(&digest))
            .newer_than(&current, deb)
            .unwrap()
            .unwrap();
        assert_eq!(update.version, Version::new(0, 10, 0));
        assert_eq!(
            update.asset.unwrap().url,
            format!("{RELEASES}/download/v0.10.0/{filename}")
        );

        for tag in ["v0.8.0", "v0.9.0", "v0.9.0+build", "v0.10.0-rc.1"] {
            assert!(
                release(tag, filename, Some(&digest))
                    .newer_than(&current, deb)
                    .unwrap()
                    .is_none()
            );
        }
        for (installer, checksum) in [(Some(Format::Arch), Some(digest.as_str())), (deb, None)] {
            assert!(
                release("v0.10.0", filename, checksum)
                    .newer_than(&current, installer)
                    .unwrap()
                    .unwrap()
                    .asset
                    .is_none()
            );
        }
    }

    #[test]
    fn rejects_truncated_oversized_and_corrupt_downloads() {
        let bytes = b"installer";
        let sha256 = format!("{:x}", Sha256::digest(bytes));
        let mut output = Vec::new();
        write_verified(bytes.as_slice(), &mut output, bytes.len() as u64, &sha256).unwrap();
        assert_eq!(output, bytes);

        for source in [b"install".as_slice(), b"installers", b"Installer"] {
            assert!(write_verified(source, io::sink(), bytes.len() as u64, &sha256).is_err());
        }
    }
}
