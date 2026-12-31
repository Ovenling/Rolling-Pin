use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::{open_existing, registrations};

struct Registration {
    path: PathBuf,
    #[cfg(windows)]
    keys: Vec<String>,
}

const IDENTITY: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/browser/identity.json"
));
const DESCRIPTION: &str = "Rolling Pin (managed by rolling-pin-browser-host)";
const MAX_MANIFEST_BYTES: u64 = 16 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    host: String,
    firefox_id: String,
    chrome_id: Option<String>,
}

fn identity() -> Result<Identity, String> {
    serde_json::from_str(IDENTITY).map_err(|error| error.to_string())
}

fn valid_chrome_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte))
}

pub(super) fn is_browser_launch(args: &[OsString]) -> Result<bool, String> {
    let origin = match args {
        // Firefox supplies the manifest path and the calling add-on ID.
        [path, addon] if Path::new(path).is_absolute() => {
            return Ok(addon == identity()?.firefox_id.as_str());
        }
        [origin] => origin,
        #[cfg(windows)]
        [origin, parent] if windows::valid_parent(parent) => origin,
        _ => return Ok(false),
    };
    let Some(origin) = origin.to_str() else {
        return Ok(false);
    };
    if !origin
        .strip_prefix("chrome-extension://")
        .and_then(|id| id.strip_suffix('/'))
        .is_some_and(valid_chrome_id)
    {
        return Ok(false);
    }
    // Linux also allows manifests maintained by Nix and system packages.
    #[cfg(not(windows))]
    {
        Ok(true)
    }
    #[cfg(windows)]
    {
        windows::chrome_allowed(&identity()?.host, origin)
    }
}

pub(super) fn install(options: &[OsString]) -> Result<(), String> {
    let identity = identity()?;
    let chrome_id = match options {
        [] => identity.chrome_id.as_deref(),
        [flag, id] if flag == "--chrome-id" => {
            Some(id.to_str().ok_or("Invalid Chrome extension ID.")?)
        }
        _ => return Err(super::USAGE.into()),
    };
    if chrome_id.is_some_and(|id| !valid_chrome_id(id)) {
        return Err("A Chrome extension ID must have exactly 32 letters from a to p.".into());
    }
    let [firefox, chrome] = registrations(&identity.host)?;
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    if !exe.with_file_name(super::CLI).is_file() {
        return Err("Install rolling-pin and rolling-pin-browser-host together.".into());
    }
    let exe = exe
        .to_str()
        .ok_or("Browser host registration requires a UTF-8 installation path.")?;
    let base = json!({
        "name": identity.host,
        "description": DESCRIPTION,
        "path": exe,
        "type": "stdio",
    });
    let mut firefox_manifest = base.clone();
    firefox_manifest["allowed_extensions"] = json!([identity.firefox_id]);
    let mut manifests = vec![(firefox, firefox_manifest)];
    if let Some(id) = chrome_id {
        let mut chrome_manifest = base;
        chrome_manifest["allowed_origins"] = json!([format!("chrome-extension://{id}/")]);
        manifests.push((chrome, chrome_manifest));
    }

    // Check every destination before replacing any registration.
    for (target, _) in &manifests {
        is_managed(&target.path, &identity.host)?;
        #[cfg(windows)]
        target.check_keys()?;
    }
    for (target, manifest) in manifests {
        write_manifest(&target.path, &manifest, &identity.host)?;
        #[cfg(windows)]
        target.register()?;
        println!("Registered {}", target.path.display());
    }
    if chrome_id.is_none() {
        println!(
            "To register Chrome, rerun install with --chrome-id and the ID shown at chrome://extensions."
        );
    }
    Ok(())
}

fn write_manifest(path: &Path, manifest: &Value, host: &str) -> Result<(), String> {
    let parent = path.parent().expect("registration path has a parent");
    let stage = || -> io::Result<tempfile::NamedTempFile> {
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, manifest)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        Ok(file)
    };
    let file = stage().map_err(|error| format!("{}: {error}", path.display()))?;
    let result = if is_managed(path, host)? {
        file.persist(path)
    } else {
        file.persist_noclobber(path)
    };
    result.map_err(|error| format!("{}: {}", path.display(), error.error))?;
    Ok(())
}

pub(super) fn uninstall() -> Result<(), String> {
    let host = identity()?.host;
    let targets = registrations(&host)?;
    #[cfg(not(windows))]
    for target in &targets {
        is_managed(&target.path, &host)?;
    }
    for target in targets {
        #[cfg(windows)]
        if !target.unregister(&host)? {
            continue;
        }
        let path = target.path;
        if is_managed(&path, &host)? {
            match fs::remove_file(&path) {
                Ok(()) => println!("Removed {}", path.display()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
        }
    }
    #[cfg(windows)]
    windows::remove_empty_directories(&host)?;
    Ok(())
}

fn absolute_env(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[cfg(not(windows))]
fn registrations(host: &str) -> Result<[Registration; 2], &'static str> {
    let home = absolute_env("HOME").ok_or("Set an absolute HOME to register Rolling Pin.")?;
    let chrome_config = absolute_env("CHROME_CONFIG_HOME")
        .or_else(|| absolute_env("XDG_CONFIG_HOME"))
        .unwrap_or_else(|| home.join(".config"));
    let filename = format!("{host}.json");
    Ok([
        home.join(".mozilla/native-messaging-hosts").join(&filename),
        chrome_config
            .join("google-chrome/NativeMessagingHosts")
            .join(filename),
    ]
    .map(|path| Registration { path }))
}

fn is_managed(path: &Path, host: &str) -> Result<bool, String> {
    let manifest = read_manifest(path, host)?;
    #[cfg(windows)]
    if let Some(value) = &manifest
        && !windows::belongs_to_this_install(value)?
    {
        return Err(format!(
            "{} belongs to a different installation.",
            path.display()
        ));
    }
    Ok(manifest.is_some())
}

fn read_manifest(path: &Path, host: &str) -> Result<Option<Value>, String> {
    let conflict = || {
        format!(
            "{} is managed by another installation method.",
            path.display()
        )
    };
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_MANIFEST_BYTES => (),
        Ok(_) => return Err(conflict()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    }
    let file = open_existing(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let manifest: Value =
        serde_json::from_reader(file.take(MAX_MANIFEST_BYTES)).map_err(|_| conflict())?;
    if manifest["name"] != host
        || manifest["description"] != DESCRIPTION
        || manifest["type"] != "stdio"
    {
        return Err(conflict());
    }
    Ok(Some(manifest))
}

#[cfg(not(windows))]
fn open_existing(path: &Path) -> io::Result<fs::File> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};

    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    OpenOptions::new()
        .read(true)
        .custom_flags(i32::try_from(flags.bits()).map_err(io::Error::other)?)
        .open(path)
}
