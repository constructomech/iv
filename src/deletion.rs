use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMethod {
    Trash,
    Permanent,
}

/// A checked target and method, frozen before asking for confirmation.
pub struct DeletePlan {
    pub original_path: PathBuf,
    pub path: PathBuf,
    pub method: DeleteMethod,
    pub is_directory: bool,
    metadata: std::fs::Metadata,
}

impl DeletePlan {
    pub fn prepare(path: PathBuf) -> Result<Self, String> {
        Self::prepare_with(path, platform::can_trash)
    }

    pub(super) fn prepare_with(
        path: PathBuf,
        can_trash: impl FnOnce(&Path) -> Result<bool, String>,
    ) -> Result<Self, String> {
        let original_path = path.clone();
        let path = checked_path(&path)?;
        let metadata = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let availability = can_trash(&path);
        let method = match availability {
            Ok(true) => DeleteMethod::Trash,
            Ok(false) => DeleteMethod::Permanent,
            Err(error) => return Err(error),
        };
        Ok(Self {
            original_path,
            is_directory: metadata.is_dir() && !metadata.is_symlink(),
            path,
            method,
            metadata,
        })
    }

    pub fn execute(self) -> Result<(), String> {
        self.execute_with(platform::trash)
    }

    fn execute_with(self, trash: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
        let current = std::fs::symlink_metadata(&self.path).map_err(|e| e.to_string())?;
        if !same_target(&self.metadata, &current) {
            return Err(rust_i18n::t!("delete.target_changed").to_string());
        }
        match self.method {
            DeleteMethod::Trash => trash(&self.path),
            DeleteMethod::Permanent => if self.is_directory {
                std::fs::remove_dir_all(&self.path)
            } else if cfg!(windows) && current.is_symlink() && self.path.is_dir() {
                std::fs::remove_dir(&self.path)
            } else {
                std::fs::remove_file(&self.path)
            }
            .map_err(|e| e.to_string()),
        }
    }
}

fn checked_path(path: &Path) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let name = absolute
        .file_name()
        .ok_or_else(|| rust_i18n::t!("delete.protected_location").to_string())?;
    let parent = absolute
        .parent()
        .ok_or_else(|| rust_i18n::t!("delete.protected_location").to_string())?;
    // Resolve the parent, not the final component: deleting a symlink must
    // never delete its target.
    let path = parent.canonicalize().map_err(|e| e.to_string())?.join(name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let parent_metadata =
            std::fs::metadata(path.parent().unwrap()).map_err(|e| e.to_string())?;
        if !metadata.is_symlink() && metadata.dev() != parent_metadata.dev() {
            return Err(rust_i18n::t!("delete.protected_location").to_string());
        }
    }
    for home in ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(std::env::var_os)
    {
        if std::fs::canonicalize(home).is_ok_and(|home| home == path) {
            return Err(rust_i18n::t!("delete.protected_location").to_string());
        }
    }
    Ok(path)
}

fn same_target(before: &std::fs::Metadata, after: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.file_type() == after.file_type()
    }
    #[cfg(not(unix))]
    {
        before.file_type() == after.file_type() && before.created().ok() == after.created().ok()
    }
}

/// Only unmodified delete keys outside text editing and disabled/modal UI.
pub fn delete_pressed(ui: &eframe::egui::Ui, target_has_focus: bool) -> bool {
    if !ui.is_enabled() || (ui.ctx().wants_keyboard_input() && !target_has_focus) {
        return false;
    }
    ui.input_mut(|input| {
        input.modifiers.is_none()
            && (input.consume_key(eframe::egui::Modifiers::NONE, eframe::egui::Key::Delete)
                || (cfg!(target_os = "macos")
                    && input
                        .consume_key(eframe::egui::Modifiers::NONE, eframe::egui::Key::Backspace)))
    })
}

pub fn context_menu(response: &eframe::egui::Response, request: &mut Option<PathBuf>, path: &Path) {
    response.context_menu(|ui| {
        if ui.button(rust_i18n::t!("delete.menu")).clicked() {
            *request = Some(path.to_path_buf());
            ui.close_menu();
        }
    });
}

#[cfg(any(target_os = "macos", windows))]
mod platform {
    use std::path::Path;
    unsafe extern "C" {
        fn iv_can_trash(path: *const u8, length: usize, error: *mut u8, capacity: usize) -> i32;
        fn iv_trash(path: *const u8, length: usize, error: *mut u8, capacity: usize) -> i32;
    }

    fn call(path: &Path, probe: bool) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        let bytes = {
            use std::os::unix::ffi::OsStrExt;
            path.as_os_str().as_bytes().to_vec()
        };
        #[cfg(windows)]
        let bytes = {
            use std::os::windows::ffi::OsStrExt;
            path.as_os_str()
                .encode_wide()
                .flat_map(u16::to_ne_bytes)
                .collect::<Vec<_>>()
        };
        let mut error = [0u8; 2048];
        let result = unsafe {
            if probe {
                iv_can_trash(bytes.as_ptr(), bytes.len(), error.as_mut_ptr(), error.len())
            } else {
                iv_trash(bytes.as_ptr(), bytes.len(), error.as_mut_ptr(), error.len())
            }
        };
        match result {
            0 => Ok(false),
            1 => Ok(true),
            _ => {
                let len = error
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(error.len());
                Err(String::from_utf8_lossy(&error[..len]).into_owned())
            }
        }
    }
    pub fn can_trash(path: &Path) -> Result<bool, String> {
        call(path, true)
    }
    pub fn trash(path: &Path) -> Result<(), String> {
        if call(path, false)? {
            Ok(())
        } else {
            Err(rust_i18n::t!("delete.trash_failed").to_string())
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use std::path::Path;
    use std::process::Command;

    pub fn can_trash(path: &Path) -> Result<bool, String> {
        let output = Command::new("gio")
            .args([
                "info",
                "--nofollow-symlinks",
                "--attributes=access::can-trash",
                "--",
            ])
            .arg(path)
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned());
        }
        let info = String::from_utf8_lossy(&output.stdout);
        if info
            .lines()
            .any(|line| line.trim() == "access::can-trash: TRUE")
        {
            Ok(true)
        } else if info
            .lines()
            .any(|line| line.trim() == "access::can-trash: FALSE")
        {
            Ok(false)
        } else {
            Err(rust_i18n::t!("delete.trash_unknown").to_string())
        }
    }

    pub fn trash(path: &Path) -> Result<(), String> {
        let output = Command::new("gio")
            .args(["trash", "--"])
            .arg(path)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permanent(path: PathBuf) -> DeletePlan {
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        DeletePlan {
            original_path: path.clone(),
            is_directory: metadata.is_dir() && !metadata.is_symlink(),
            path,
            metadata,
            method: DeleteMethod::Permanent,
        }
    }

    #[test]
    fn preflight_selects_method_without_deleting_and_unknown_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"photo").unwrap();
        let trash = DeletePlan::prepare_with(path.clone(), |_| Ok(true)).unwrap();
        assert_eq!(trash.method, DeleteMethod::Trash);
        let permanent = DeletePlan::prepare_with(path.clone(), |_| Ok(false)).unwrap();
        assert_eq!(permanent.method, DeleteMethod::Permanent);
        assert!(DeletePlan::prepare_with(path.clone(), |_| Err("offline".into())).is_err());
        assert!(path.exists());
        drop(trash);
        drop(permanent);
        assert!(path.exists());
    }

    #[test]
    fn delete_key_is_consumed_once_and_ignored_while_editing_or_disabled() {
        use eframe::egui;
        let ctx = egui::Context::default();
        let key_input = || egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Delete,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(key_input(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add_enabled_ui(false, |ui| assert!(!delete_pressed(ui, false)));
                assert!(delete_pressed(ui, false));
                assert!(!delete_pressed(ui, false));
            });
        });
        let _ = ctx.run(key_input(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let response = ui.text_edit_singleline(&mut String::from("search"));
                response.request_focus();
                assert!(!delete_pressed(ui, false));
            });
        });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_preflight_does_not_modify_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"photo").unwrap();
        let plan = DeletePlan::prepare(path.clone()).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(std::fs::read(&path).unwrap(), b"photo");
        assert_eq!(plan.original_path, path);
        assert_eq!(plan.method, DeleteMethod::Trash);
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    #[ignore = "Moves disposable fixtures to the system Trash; run explicitly on an ephemeral CI runner"]
    fn native_trash_recovers_file_and_nonempty_directory() {
        #[cfg(target_os = "linux")]
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap()).join(".local/share")
            });
        #[cfg(target_os = "linux")]
        let dir = {
            std::fs::create_dir_all(&data_home).unwrap();
            tempfile::Builder::new()
                .prefix("iv-delete-native-")
                .tempdir_in(&data_home)
                .unwrap()
        };
        #[cfg(windows)]
        let dir = tempfile::Builder::new()
            .prefix("iv-delete-native-")
            .tempdir()
            .unwrap();
        let unique = dir.path().file_name().unwrap().to_string_lossy();
        for directory in [false, true] {
            let name = format!(
                "{unique}-{}",
                if directory {
                    "album"
                } else {
                    "photo with spaces-\u{e9}.jpg"
                }
            );
            let path = dir.path().join(&name);
            let content = if directory {
                std::fs::create_dir(&path).unwrap();
                path.join("photo.jpg")
            } else {
                path.clone()
            };
            std::fs::write(&content, b"recoverable iv deletion fixture").unwrap();
            let plan = DeletePlan::prepare(path.clone()).unwrap();
            assert_eq!(plan.method, DeleteMethod::Trash);
            assert!(path.exists(), "preflight must not delete the fixture");
            #[cfg(windows)]
            let restore_path = plan.path.clone();
            plan.execute().unwrap();
            assert!(
                !path.exists(),
                "the confirmed item must leave its original location"
            );

            #[cfg(target_os = "linux")]
            {
                let trash = data_home.join("Trash");
                let trashed = trash.join("files").join(&name);
                let info = trash.join("info").join(format!("{name}.trashinfo"));
                assert!(
                    info.exists(),
                    "Trash metadata must exist; absence is not enough to prove recycling"
                );
                assert_eq!(
                    std::fs::read(if directory {
                        trashed.join("photo.jpg")
                    } else {
                        trashed.clone()
                    })
                    .unwrap(),
                    b"recoverable iv deletion fixture"
                );
                std::fs::rename(&trashed, &path).unwrap();
                std::fs::remove_file(&info).unwrap();
            }
            #[cfg(windows)]
            {
                let status = std::process::Command::new("powershell.exe")
                    .args(["-NoProfile", "-NonInteractive", "-File"])
                    .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/restore_recycle.ps1"))
                    .arg("-OriginalPath")
                    .arg(&restore_path)
                    .status()
                    .unwrap();
                assert!(
                    status.success(),
                    "the selected item must be recoverable from the Recycle Bin"
                );
            }
            assert_eq!(
                std::fs::read(&content).unwrap(),
                b"recoverable iv deletion fixture"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Requires the disposable SMB share created by Windows CI"]
    fn native_trash_network_preflight_and_failure_never_nukes() {
        let share = PathBuf::from(
            std::env::var_os("IV_TEST_NETWORK_DIR")
                .expect("Windows CI must configure a disposable SMB share"),
        );
        let dir = tempfile::tempdir_in(&share).unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"network photo").unwrap();
        let mut plan = DeletePlan::prepare(path.clone()).unwrap();
        assert_eq!(plan.method, DeleteMethod::Permanent);
        assert_eq!(std::fs::read(&path).unwrap(), b"network photo");
        // Even if availability changes after a Trash confirmation, the native
        // recycle operation must fail instead of deleting a network file.
        plan.method = DeleteMethod::Trash;
        assert!(plan.execute().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"network photo");
        DeletePlan::prepare(path.clone())
            .unwrap()
            .execute()
            .unwrap();
        assert!(!path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn permanent_directory_symlink_deletion_preserves_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("album");
        std::fs::create_dir(&target).unwrap();
        let photo = target.join("photo.jpg");
        std::fs::write(&photo, b"keep").unwrap();
        let link = dir.path().join("link");
        std::os::windows::fs::symlink_dir(&target, &link).unwrap();
        let plan = DeletePlan::prepare_with(link.clone(), |_| Ok(false)).unwrap();
        assert!(!plan.is_directory);
        plan.execute().unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(std::fs::read(photo).unwrap(), b"keep");
    }

    #[cfg(windows)]
    #[test]
    fn native_recycle_rejects_path_normalization_that_changes_target() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let original = parent.join("photo.jpg ");
        let decoy = parent.join("photo.jpg");
        std::fs::write(&original, b"original with trailing space").unwrap();
        std::fs::write(&decoy, b"keep ordinary name").unwrap();
        assert!(platform::trash(&original).is_err());
        assert_eq!(
            std::fs::read(original).unwrap(),
            b"original with trailing space"
        );
        assert_eq!(std::fs::read(decoy).unwrap(), b"keep ordinary name");
    }

    #[test]
    fn permanent_deletes_only_confirmed_file_or_directory() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo.jpg");
        let keep = dir.path().join("keep.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        std::fs::write(&keep, b"keep").unwrap();
        permanent(photo.clone()).execute().unwrap();
        assert!(!photo.exists());
        assert!(keep.exists());
        let folder = dir.path().join("album");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("photo.jpg"), b"photo").unwrap();
        permanent(folder.clone()).execute().unwrap();
        assert!(!folder.exists());
        assert!(keep.exists());
    }

    #[test]
    fn trash_failure_never_falls_back_to_permanent_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"photo").unwrap();
        let mut plan = permanent(path.clone());
        plan.method = DeleteMethod::Trash;
        assert!(plan.execute_with(|_| Err("unavailable".into())).is_err());
        assert!(path.exists());
    }

    #[test]
    fn protects_roots() {
        let root = std::env::current_dir()
            .unwrap()
            .ancestors()
            .last()
            .unwrap()
            .to_path_buf();
        assert!(checked_path(&root).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_deletion_preserves_target_and_replacement_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("album");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            checked_path(&link).unwrap(),
            dir.path().canonicalize().unwrap().join("link")
        );
        permanent(link.clone()).execute().unwrap();
        assert!(target.exists());
        std::fs::write(&link, b"original").unwrap();
        let plan = permanent(link.clone());
        std::fs::rename(&link, dir.path().join("old")).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(plan.execute().is_err());
        assert!(target.exists());
    }
}
