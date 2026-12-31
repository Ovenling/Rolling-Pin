use super::{Registration, absolute_env, read_manifest};
use rolling_pin_windows::registry;
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

pub(super) fn valid_parent(parent: &OsStr) -> bool {
    parent
        .to_str()
        .and_then(|arg| arg.strip_prefix("--parent-window="))
        .is_some_and(|handle| !handle.is_empty() && handle.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn chrome_allowed(host: &str, origin: &str) -> Result<bool, String> {
    let [_, chrome] = registrations(host)?;
    allowed_origin(&chrome.path, host, origin)
}

fn allowed_origin(path: &Path, host: &str, origin: &str) -> Result<bool, String> {
    let Some(manifest) = read_manifest(path, host)? else {
        return Ok(false);
    };
    Ok(belongs_to_this_install(&manifest)? && manifest["allowed_origins"] == json!([origin]))
}

pub(super) fn registrations(host: &str) -> Result<[Registration; 2], &'static str> {
    let root = absolute_env("LOCALAPPDATA")
        .ok_or("Set an absolute LOCALAPPDATA to register Rolling Pin.")?
        .join(r"ing.ovenl.rolling_pin\NativeMessagingHosts");
    let key = |browser: &str| format!(r"Software\{browser}\NativeMessagingHosts\{host}");
    let filename = format!("{host}.json");
    Ok([
        Registration {
            path: root.join("firefox").join(&filename),
            keys: vec![key("Mozilla")],
        },
        Registration {
            path: root.join("chrome").join(filename),
            keys: vec![key(r"Google\Chrome"), key("Chromium")],
        },
    ])
}

pub(super) fn belongs_to_this_install(manifest: &Value) -> Result<bool, String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    Ok(manifest["path"]
        .as_str()
        .is_some_and(|path| Path::new(path) == exe))
}

pub(super) fn open_existing(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

impl Registration {
    pub(super) fn check_keys(&self) -> Result<(), String> {
        for key in &self.keys {
            if let Some(existing) =
                registry::manifest_path(key).map_err(|error| format!(r"HKCU\{key}: {error}"))?
                && existing != self.path
            {
                return Err(format!(
                    r"HKCU\{key} already points to {}.",
                    existing.display()
                ));
            }
        }
        Ok(())
    }

    pub(super) fn register(&self) -> Result<(), String> {
        for key in &self.keys {
            registry::register(key, &self.path).map_err(|error| format!(r"HKCU\{key}: {error}"))?;
        }
        Ok(())
    }

    pub(super) fn unregister(&self, host: &str) -> Result<bool, String> {
        if let Some(manifest) = read_manifest(&self.path, host)?
            && !belongs_to_this_install(&manifest)?
        {
            return Ok(false);
        }
        // A failed install can leave only one registry entry or no manifest.
        for key in &self.keys {
            registry::unregister(key, &self.path)
                .map_err(|error| format!(r"HKCU\{key}: {error}"))?;
        }
        Ok(true)
    }
}

pub(super) fn remove_empty_directories(host: &str) -> Result<(), String> {
    let [firefox, chrome] = registrations(host)?;
    for path in [&firefox.path, &chrome.path] {
        if let Some(directory) = path.parent() {
            let _ = fs::remove_dir(directory);
        }
    }
    if let Some(root) = firefox.path.parent().and_then(Path::parent) {
        let _ = fs::remove_dir(root);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{allowed_origin, valid_parent};
    use crate::browser::registration::{DESCRIPTION, identity};
    use serde_json::json;
    use std::{env, fs};

    #[test]
    fn manifests_live_inside_the_local_app_directory() {
        let host = identity().unwrap().host;
        let registrations = super::registrations(&host).unwrap();
        let root = std::path::PathBuf::from(env::var_os("LOCALAPPDATA").unwrap())
            .join("ing.ovenl.rolling_pin")
            .join("NativeMessagingHosts");
        for (manifest, browser) in registrations.iter().zip(["firefox", "chrome"]) {
            assert_eq!(
                manifest.path,
                root.join(browser).join(format!("{host}.json"))
            );
        }
    }

    #[test]
    fn chrome_accepts_only_the_registered_origin_and_executable() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("host.json");
        let host = identity().unwrap().host;
        let allowed = "chrome-extension://abcdefghijklmnopabcdefghijklmnop/";
        let other = "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/";
        let mut manifest = json!({
            "name": host,
            "type": "stdio",
            "description": DESCRIPTION,
            "path": env::current_exe().unwrap(),
            "allowed_origins": [allowed],
        });
        assert!(!allowed_origin(&path, &host, allowed).unwrap());
        fs::write(&path, manifest.to_string()).unwrap();
        assert!(allowed_origin(&path, &host, allowed).unwrap());
        assert!(!allowed_origin(&path, &host, other).unwrap());
        manifest["path"] = json!(temporary.path().join("another-copy.exe"));
        fs::write(&path, manifest.to_string()).unwrap();
        assert!(!allowed_origin(&path, &host, allowed).unwrap());
    }

    #[test]
    fn accepts_only_decimal_parent_handles_including_a_service_worker() {
        for handle in ["--parent-window=0", "--parent-window=78193"] {
            assert!(valid_parent(handle.as_ref()));
        }
        for handle in [
            "0",
            "--parent-window=",
            "--parent-window=-1",
            "--parent-window=12x",
        ] {
            assert!(!valid_parent(handle.as_ref()));
        }
    }
}
