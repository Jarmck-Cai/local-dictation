//! Safety checks for the user-chosen Quick Note root.

use super::storage::{self, QuickNoteDirectoryInfo};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForbiddenKind {
    AppData,
    Install,
    Temp,
}

impl ForbiddenKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::AppData => "quick_note_directory_app_data",
            Self::Install => "quick_note_directory_install",
            Self::Temp => "quick_note_directory_temp",
        }
    }
}

/// Locations that are cleaned automatically or owned by the application,
/// plus sync roots reported by the operating system or sync clients.
#[derive(Debug, Clone, Default)]
pub struct DirectoryPolicy {
    pub forbidden: Vec<(ForbiddenKind, PathBuf)>,
    pub sync_roots: Vec<PathBuf>,
}

impl DirectoryPolicy {
    pub fn forbid(&mut self, kind: ForbiddenKind, path: PathBuf) {
        // A filesystem root would forbid everything on that drive.
        if path.is_absolute() && path.parent().is_some() {
            self.forbidden.push((kind, path));
        }
    }

    pub fn forbid_app_data(&mut self, root: &Path) {
        for path in [
            root.join("recordings"),
            root.join("meetings"),
            root.to_path_buf(),
        ] {
            self.forbid(ForbiddenKind::AppData, path);
        }
    }

    /// An executable kept loose in the home folder has no install folder.
    pub fn forbid_install(&mut self, path: PathBuf, home: &Path) {
        if !is_within(home, &path) {
            self.forbid(ForbiddenKind::Install, path);
        }
    }

    pub fn forbidden_kind(&self, path: &Path) -> Option<ForbiddenKind> {
        self.forbidden
            .iter()
            .find(|(_, root)| is_within(path, root))
            .map(|(kind, _)| *kind)
    }

    pub fn is_sync_folder(&self, path: &Path) -> bool {
        storage::looks_like_sync_folder(path)
            || self.sync_roots.iter().any(|root| is_within(path, root))
            || has_sync_marker(path)
    }
}

/// Comparable components: lowercase on Windows, without the `\\?\` prefix.
fn components(path: &Path) -> Vec<String> {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        windows_components(&text)
    } else {
        text.split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_string)
            .collect()
    }
}

pub fn windows_components(text: &str) -> Vec<String> {
    let text = text.replace('/', "\\").to_lowercase();
    let text = if let Some(rest) = text.strip_prefix(r"\\?\unc\") {
        rest.to_string()
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text
    };
    text.split('\\')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_string)
        .collect()
}

/// Resolve links and short names through the deepest existing ancestor.
fn resolved(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if let Ok(mut real) = fs::canonicalize(current) {
            real.extend(missing.iter().rev());
            return real;
        }
        match (current.file_name(), current.parent()) {
            (Some(name), Some(parent)) => {
                missing.push(name.to_os_string());
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

pub fn is_within(path: &Path, root: &Path) -> bool {
    let within = |path: &Path, root: &Path| {
        let root = components(root);
        !root.is_empty() && components(path).starts_with(&root)
    };
    within(path, root) || within(&resolved(path), &resolved(root))
}

fn has_sync_marker(path: &Path) -> bool {
    path.ancestors().any(|dir| {
        [".stfolder", ".dropbox.cache"]
            .iter()
            .any(|marker| dir.join(marker).exists())
            // Dropbox marks its root with a file; `~/.dropbox` is a folder.
            || dir.join(".dropbox").is_file()
            || has_cloud_attributes(dir)
    })
}

#[cfg(windows)]
fn has_cloud_attributes(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    // RECALL_ON_OPEN | PINNED | UNPINNED | RECALL_ON_DATA_ACCESS
    const CLOUD: u32 = 0x0004_0000 | 0x0008_0000 | 0x0010_0000 | 0x0040_0000;
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_attributes() & CLOUD != 0)
}

#[cfg(not(windows))]
fn has_cloud_attributes(_path: &Path) -> bool {
    false
}

/// Sync roots named by OneDrive environment variables and Dropbox's info file.
pub fn system_sync_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect();
    let mut infos = vec![home.join(".dropbox").join("info.json")];
    for var in ["APPDATA", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            infos.push(PathBuf::from(base).join("Dropbox").join("info.json"));
        }
    }
    for info in infos {
        if let Ok(bytes) = fs::read(info) {
            roots.extend(dropbox_roots(&bytes));
        }
    }
    roots
}

pub fn dropbox_roots(info: &[u8]) -> Vec<PathBuf> {
    let Ok(serde_json::Value::Object(accounts)) = serde_json::from_slice(info) else {
        return Vec::new();
    };
    accounts
        .values()
        .filter_map(|account| account.get("path")?.as_str())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect()
}

pub fn is_custom(configured: Option<&str>, home: &Path) -> bool {
    storage::resolve_directory(configured, home) != storage::default_directory(home)
}

/// Validate a newly chosen folder. `Ok(None)` selects the default folder.
pub fn validate_choice(
    path: &str,
    home: &Path,
    policy: &DirectoryPolicy,
) -> Result<Option<String>, String> {
    let Some(stored) = storage::validate_directory_choice(path, home)? else {
        return Ok(None);
    };
    let candidate = Path::new(&stored);
    if let Some(kind) = policy.forbidden_kind(candidate) {
        return Err(kind.code().into());
    }
    match fs::metadata(candidate) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err("quick_note_directory_not_directory".into()),
        Err(_) => return Err("quick_note_directory_missing".into()),
    }
    storage::check_root_links(candidate)?;
    if !storage::probe_writable(candidate) {
        return Err("quick_note_directory_not_writable".into());
    }
    Ok(Some(stored))
}

/// Describe the stored folder. Problems are reported, never repaired here.
pub fn describe(
    configured: Option<&str>,
    home: &Path,
    policy: &DirectoryPolicy,
) -> QuickNoteDirectoryInfo {
    let mut info = storage::directory_info(configured, home);
    let path = PathBuf::from(&info.path);
    info.looks_like_sync_folder = policy.is_sync_folder(&path);
    info.problem = if let Some(kind) = policy.forbidden_kind(&path) {
        Some(kind.code().to_string())
    } else if !info.is_default && !info.exists {
        Some("quick_note_directory_missing".into())
    } else if !info.writable {
        Some("quick_note_directory_not_writable".into())
    } else {
        None
    };
    info
}

/// Create the per-note folder. Only the default root may be created on demand.
pub fn create_note_folder(root: &Path, folder: &Path, custom: bool) -> Result<(), String> {
    let relative = folder
        .strip_prefix(root)
        .map_err(|_| "quick_note_snapshot_mismatch".to_string())?;
    if !custom {
        return fs::create_dir_all(folder).map_err(|e| format!("quick_note_mkdir_failed:{e}"));
    }
    if !root.is_dir() {
        return Err("quick_note_directory_missing".into());
    }
    // `create_dir` cannot recreate the root if it disappears meanwhile.
    let mut current = root.to_path_buf();
    for part in relative.components() {
        current.push(part);
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && current.is_dir() => {
            }
            Err(error) => return Err(format!("quick_note_mkdir_failed:{error}")),
        }
    }
    Ok(())
}
