#![allow(dead_code)]

use iv::media;
use rust_i18n::t;
use std::env;
use std::path::{Path, PathBuf};
use std::process;

use eframe::egui;

rust_i18n::i18n!("locales", fallback = "en");

mod app;
mod decode;
mod deletion;
mod develop;
mod enumerator;
mod folder_tree;
mod grid;
mod grid_view;
mod image_view;
mod launcher;

fn main() {
    env_logger::init();

    let args: Vec<String> = env::args().collect();
    let log_enabled = args.iter().any(|a| a == "--log");

    // Find the path argument (skip flags)
    let path = args
        .iter()
        .skip(1)
        .find(|a| !a.starts_with("--"))
        .map(PathBuf::from);

    let path = match path {
        Some(p) => p,
        None => {
            eprintln!("{}", t!("usage"));
            process::exit(1);
        }
    };

    if !path.exists() {
        eprintln!(
            "{}",
            t!("error.path_not_found", path = path.display().to_string())
        );
        process::exit(1);
    }

    let is_folder = path.is_dir();
    let title = t!(
        "window.title",
        name = path.file_name().unwrap_or_default().to_string_lossy()
    );

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([1280.0, 720.0]),
        ..Default::default()
    };

    if let Err(e) = eframe::run_native(
        "iv",
        native_options,
        Box::new(move |_cc| {
            if is_folder {
                Ok(Box::new(IvApp::new_folder(path, log_enabled)))
            } else {
                Ok(Box::new(IvApp::new_image(path, log_enabled)))
            }
        }),
    ) {
        eprintln!("{}", t!("error.app_failed", err = e.to_string()));
        process::exit(1);
    }
}

/// What the app is viewing.
enum AppMode {
    /// Grid/folder view.
    Grid,
    /// Full-resolution image view.
    Image(Box<image_view::ImageView>),
}

enum DeleteState {
    Checking(std::sync::mpsc::Receiver<Result<deletion::DeletePlan, String>>),
    Confirm(deletion::DeletePlan),
    Working {
        path: PathBuf,
        receiver: std::sync::mpsc::Receiver<Result<(), String>>,
    },
    Error(String),
}

/// The iv application.
struct IvApp {
    deletion: Option<DeleteState>,
    grid_view: grid_view::GridView,
    folder_tree: folder_tree::FolderTree,
    enum_handle: Option<enumerator::EnumHandle>,
    enum_done: bool,
    current_folder: PathBuf,
    folder_pane_open: bool,
    log_enabled: bool,
    mode: AppMode,
}

impl IvApp {
    fn new_folder(path: PathBuf, log_enabled: bool) -> Self {
        let grid = Self::new_grid(log_enabled);
        let folder_pane_open = !folder_has_direct_media(&path);
        Self {
            deletion: None,
            grid_view: grid_view::GridView::new(grid),
            folder_tree: folder_tree::FolderTree::new(path.clone()),
            enum_handle: Some(enumerator::enumerate_folder(path.clone())),
            enum_done: false,
            current_folder: path,
            folder_pane_open,
            log_enabled,
            mode: AppMode::Grid,
        }
    }

    fn new_image(path: PathBuf, log_enabled: bool) -> Self {
        let mut grid = Self::new_grid(log_enabled);
        let idx = grid.add_tile_with_path(path);
        if let Some(live_video) = media::find_live_video_for_image(grid.tile_path(idx)) {
            grid.set_tile_live_video(idx, live_video);
        }
        let paths = grid.all_paths();
        let live_videos = vec![grid.tile_live_video(idx).map(PathBuf::from)];
        let current_folder = paths
            .first()
            .and_then(|path| path.parent())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            deletion: None,
            grid_view: grid_view::GridView::new(grid),
            folder_tree: folder_tree::FolderTree::new(current_folder.clone()),
            enum_handle: None,
            enum_done: true,
            current_folder,
            folder_pane_open: false,
            log_enabled,
            mode: AppMode::Image(Box::new(image_view::ImageView::new(
                paths,
                live_videos,
                idx,
            ))),
        }
    }

    fn new_grid(log_enabled: bool) -> grid::Grid {
        let mut grid = grid::Grid::new(grid::GridConfig::default());
        if log_enabled {
            grid.enable_logging();
        }
        grid
    }

    fn request_delete(&mut self, path: PathBuf, ctx: &egui::Context) {
        if self.deletion.is_some() {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        self.deletion = Some(DeleteState::Checking(receiver));
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = deletion::DeletePlan::prepare(path);
            let _ = sender.send(result);
            ctx.request_repaint();
        });
    }

    fn refresh_after_delete(&mut self, deleted: &Path) {
        let mode = std::mem::replace(&mut self.mode, AppMode::Grid);
        let mut folder = self.current_folder.clone();
        if folder.starts_with(deleted) {
            folder = deleted.parent().unwrap_or(&folder).to_path_buf();
        }
        while !folder.is_dir() {
            let Some(parent) = folder.parent() else { break };
            folder = parent.to_path_buf();
        }
        let root = self.folder_tree.root_path().to_path_buf();
        self.folder_tree.re_root(if root.starts_with(deleted) {
            folder.clone()
        } else {
            root
        });
        // Re-enumeration discards stale file lists and bumps the worker
        // generation, so deleted tile indices can never receive old results.
        self.current_folder = PathBuf::new();
        self.open_folder(folder);
        if let AppMode::Image(mut view) = mode
            && view.remove_deleted(deleted)
        {
            self.mode = AppMode::Image(view);
        }
    }

    fn poll_deletion(&mut self) {
        let outcome = match &self.deletion {
            Some(DeleteState::Checking(receiver)) => match receiver.try_recv() {
                Ok(Ok(plan)) => Some(Ok(plan)),
                Ok(Err(error)) => Some(Err(error)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err(t!("delete.worker_failed").to_string()))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            },
            Some(DeleteState::Working { path, receiver }) => match receiver.try_recv() {
                Ok(Ok(())) => {
                    let path = path.clone();
                    self.deletion = None;
                    self.refresh_after_delete(&path);
                    return;
                }
                Ok(Err(error)) => Some(Err(error)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err(t!("delete.worker_failed").to_string()))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            },
            _ => None,
        };
        if let Some(outcome) = outcome {
            self.deletion = Some(match outcome {
                Ok(plan) => DeleteState::Confirm(plan),
                Err(error) => {
                    log::error!("Deletion error: {error}");
                    DeleteState::Error(error)
                }
            });
        }
    }

    fn show_delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(state) = &self.deletion else { return };
        let mut confirm = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::new("iv_delete_confirmation")).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.heading(t!("delete.title"));
            match state {
                DeleteState::Checking(_) => {
                    ui.spinner();
                    ui.label(t!("delete.checking"));
                    cancel = ui.button(t!("delete.cancel")).clicked();
                }
                DeleteState::Confirm(plan) => {
                    let permanent = plan.method == deletion::DeleteMethod::Permanent;
                    ui.label(if permanent {
                        t!("delete.permanent_confirm")
                    } else {
                        t!("delete.trash_confirm")
                    });
                    ui.label(plan.path.display().to_string());
                    if plan.is_directory {
                        ui.label(t!("delete.contents"));
                    }
                    if permanent {
                        ui.label(
                            egui::RichText::new(t!("delete.permanent_warning"))
                                .color(egui::Color32::from_rgb(255, 80, 80))
                                .strong(),
                        );
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        cancel = ui.button(t!("delete.cancel")).clicked();
                        confirm = ui
                            .button(if permanent {
                                t!("delete.permanent_button")
                            } else {
                                t!("delete.trash_button")
                            })
                            .clicked();
                    });
                }
                DeleteState::Working { .. } => {
                    ui.spinner();
                    ui.label(t!("delete.working"));
                }
                DeleteState::Error(error) => {
                    ui.label(
                        egui::RichText::new(t!("delete.failed", error = error))
                            .color(egui::Color32::from_rgb(255, 80, 80)),
                    );
                    cancel = ui.button(t!("delete.close")).clicked();
                }
            }
        });
        if (cancel || modal.should_close())
            && !matches!(self.deletion, Some(DeleteState::Working { .. }))
        {
            self.deletion = None;
        } else if confirm && let Some(DeleteState::Confirm(plan)) = self.deletion.take() {
            let path = plan.original_path.clone();
            let (sender, receiver) = std::sync::mpsc::channel();
            self.deletion = Some(DeleteState::Working { path, receiver });
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = sender.send(plan.execute());
                ctx.request_repaint();
            });
        }
    }

    fn open_folder(&mut self, path: PathBuf) {
        if path == self.current_folder {
            return;
        }
        let sort_mode = self.grid_view.grid().sort_mode();
        let mut grid = Self::new_grid(self.log_enabled);
        grid.set_sort_mode(sort_mode);
        self.grid_view.replace_grid(grid);
        self.enum_handle = Some(enumerator::enumerate_folder(path.clone()));
        self.enum_done = false;
        self.current_folder = path.clone();
        // If the new folder is still inside the existing tree's subtree, just
        // move the selection. Otherwise (typical "go up" via breadcrumb),
        // re-root the tree at the new folder so it shows that folder's
        // siblings and children.
        if path.starts_with(self.folder_tree.root_path()) {
            self.folder_tree.set_selected(path);
        } else {
            self.folder_tree.re_root(path);
        }
        self.mode = AppMode::Grid;
    }

    fn poll_enumerator(&mut self) {
        if let Some(ref handle) = self.enum_handle {
            loop {
                match handle.receiver.try_recv() {
                    Ok(enumerator::EnumMessage::Found { path, live_video }) => {
                        let grid = self.grid_view.grid_mut();
                        let idx = grid
                            .find_tile_by_path(&path)
                            .unwrap_or_else(|| grid.add_tile_with_path(path));
                        if let Some(live_video) = live_video {
                            grid.set_tile_live_video(idx, live_video);
                        }
                    }
                    Ok(enumerator::EnumMessage::Done(_)) => {
                        self.enum_done = true;
                        break;
                    }
                    Ok(enumerator::EnumMessage::Error(e)) => {
                        log::error!("Enumeration error: {e}");
                        self.enum_done = true;
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.enum_done = true;
                        break;
                    }
                }
            }
        }
        if self.enum_done {
            self.enum_handle = None;
        }
    }

    fn show_grid_mode(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if self.folder_pane_open {
            egui::SidePanel::left("iv_folder_tree_pane")
                .resizable(true)
                .default_width(260.0)
                .width_range(180.0..=420.0)
                .show_inside(ui, |ui| {
                    self.show_folder_pane(ui);
                });
        }

        self.show_folder_bar(ui);

        if let Some(clicked_idx) = self.grid_view.show(ctx, ui) {
            if let Some(path) = self
                .grid_view
                .grid()
                .all_paths_with_positions()
                .into_iter()
                .find_map(|(pos, path)| (pos == clicked_idx).then_some(path))
                && media::is_video_file(&path)
            {
                launcher::open_with_default_app(path);
                return;
            }

            let paths_with_positions: Vec<_> = self
                .grid_view
                .grid()
                .all_paths_with_live_videos()
                .into_iter()
                .filter(|(_, path, _)| media::is_image_file(path))
                .collect();
            let image_index = paths_with_positions
                .iter()
                .position(|(pos, _, _)| *pos == clicked_idx);
            if let Some(image_index) = image_index {
                let live_videos = paths_with_positions
                    .iter()
                    .map(|(_, _, live_video)| live_video.clone())
                    .collect();
                let paths = paths_with_positions
                    .into_iter()
                    .map(|(_, path, _)| path)
                    .collect();
                self.mode = AppMode::Image(Box::new(image_view::ImageView::new(
                    paths,
                    live_videos,
                    image_index,
                )));
            }
        }
    }

    fn show_folder_pane(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(rust_i18n::t!("folders.title"))
                    .color(egui::Color32::from_rgb(210, 210, 210))
                    .size(14.0)
                    .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_sized([22.0, 20.0], egui::Button::new(t!("folders.hide_button")))
                    .on_hover_text(rust_i18n::t!("folders.hide"))
                    .clicked()
                {
                    self.folder_pane_open = false;
                }
            });
        });
        ui.separator();
        if let Some(path) = self.folder_tree.show(ui) {
            self.open_folder(path);
        }
    }

    fn show_folder_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if !self.folder_pane_open
                && ui
                    .add_sized([22.0, 20.0], egui::Button::new(t!("folders.show_button")))
                    .on_hover_text(rust_i18n::t!("folders.show"))
                    .clicked()
            {
                self.folder_pane_open = true;
            }
            ui.add_space(2.0);

            let segments = breadcrumb_segments(&self.current_folder);
            let last = segments.len().saturating_sub(1);
            let separator = rust_i18n::t!("folders.breadcrumb_separator").to_string();
            let mut clicked: Option<PathBuf> = None;

            for (i, (label, path)) in segments.iter().enumerate() {
                if i == last {
                    // The current folder is rendered as plain text so it
                    // visually communicates "you are here" and isn't a
                    // distracting click target.
                    ui.label(
                        egui::RichText::new(label)
                            .color(egui::Color32::from_rgb(210, 210, 210))
                            .size(12.0),
                    );
                } else {
                    let response = ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(label)
                                    .color(egui::Color32::from_rgb(160, 160, 160))
                                    .size(12.0),
                            )
                            .frame(false),
                        )
                        .on_hover_text(rust_i18n::t!(
                            "folders.breadcrumb_segment_hover",
                            path = path.display().to_string()
                        ));
                    if response.clicked() {
                        clicked = Some(path.clone());
                    }
                }

                if i != last {
                    ui.label(
                        egui::RichText::new(&separator)
                            .color(egui::Color32::from_rgb(110, 110, 110))
                            .size(12.0),
                    );
                }
            }

            if let Some(path) = clicked {
                self.open_folder(path);
            }
        });
        ui.add_space(4.0);
    }
}

/// Split a path into breadcrumb segments. Each entry is `(display_label,
/// cumulative_path)`, where `cumulative_path` is the path you'd navigate to
/// if the user clicked that segment.
///
/// On Windows, the first segment is the drive prefix (e.g., `U:\`) so the
/// user can navigate to the drive root. Across platforms, the first segment
/// shown to the user reflects whatever `Path::ancestors` produces for the
/// shallowest non-empty ancestor; on POSIX this is `/`.
///
/// Returns an empty vec for an empty path.
fn breadcrumb_segments(path: &Path) -> Vec<(String, PathBuf)> {
    let mut ancestors: Vec<&Path> = path.ancestors().collect();
    ancestors.reverse();

    let mut out = Vec::with_capacity(ancestors.len());
    for ancestor in ancestors {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        let label = if let Some(name) = ancestor.file_name() {
            name.to_string_lossy().into_owned()
        } else {
            // `ancestor` has no file_name, meaning it's a root prefix
            // (`C:\`, `\\server\share\`, or POSIX `/`). Render the prefix
            // verbatim, falling back to the localized root label so we
            // never produce an empty segment.
            let prefix = ancestor.to_string_lossy();
            if prefix.is_empty() {
                rust_i18n::t!("folders.breadcrumb_root_label").to_string()
            } else {
                prefix.into_owned()
            }
        };
        out.push((label, ancestor.to_path_buf()));
    }
    out
}

impl eframe::App for IvApp {
    fn update(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        self.poll_deletion();
        self.poll_enumerator();

        if !self.enum_done {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }

        eframe::egui::CentralPanel::default()
            .frame(
                eframe::egui::Frame::NONE
                    .fill(eframe::egui::Color32::from_rgb(30, 30, 30))
                    .inner_margin(8.0),
            )
            .show(ctx, |ui| {
                ui.add_enabled_ui(self.deletion.is_none(), |ui| match &mut self.mode {
                    AppMode::Grid => {
                        self.show_grid_mode(ctx, ui);
                    }
                    AppMode::Image(view) => {
                        let go_back = view.show(ctx, ui);
                        if go_back {
                            self.mode = AppMode::Grid;
                        }
                    }
                });
            });
        let mut request = self
            .folder_tree
            .take_delete_request()
            .or_else(|| self.grid_view.take_delete_request());
        if let AppMode::Image(view) = &mut self.mode {
            request = view.take_delete_request().or(request);
        }
        if let Some(path) = request {
            self.request_delete(path, ctx);
        }
        self.show_delete_dialog(ctx);
    }
}

impl Drop for IvApp {
    fn drop(&mut self) {
        let log_path = std::env::temp_dir().join("iv_grid_log.json");
        if let Some(path) = self.grid_view.grid().dump_log(&log_path) {
            eprintln!("{}", t!("log.written", path = path.display().to_string()));
        }
    }
}

fn folder_has_direct_media(path: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };

    entries.filter_map(Result::ok).any(|entry| {
        entry.file_type().is_ok_and(|file_type| file_type.is_file())
            && media::is_media_file(&entry.path())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn confirmation_renders_permanent_warning_and_escape_cancels_without_deleting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        fs::write(&path, b"photo").unwrap();
        let mut app = IvApp::new_folder(dir.path().to_path_buf(), false);
        app.deletion = Some(DeleteState::Confirm(
            deletion::DeletePlan::prepare_with(path.clone(), |_| Ok(false)).unwrap(),
        ));
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.show_delete_dialog(ctx));
        let output = ctx.run(egui::RawInput::default(), |ctx| app.show_delete_dialog(ctx));
        let warning = t!("delete.permanent_warning");
        assert!(output.shapes.iter().any(|shape| {
            if let egui::Shape::Text(text) = &shape.shape {
                text.galley.job.text == warning
                    && text
                        .galley
                        .job
                        .sections
                        .iter()
                        .all(|section| section.format.color == egui::Color32::from_rgb(255, 80, 80))
            } else {
                false
            }
        }));
        assert!(matches!(app.deletion, Some(DeleteState::Confirm(_))));
        assert!(path.exists());
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ctx| app.show_delete_dialog(ctx),
        );
        assert!(app.deletion.is_none());
        assert!(path.exists());
    }

    #[test]
    fn confirmed_deletion_refreshes_grid_without_stale_enumeration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        let keep = dir.path().join("keep.jpg");
        fs::write(&path, b"photo").unwrap();
        fs::write(&keep, b"keep").unwrap();
        let mut app = IvApp::new_folder(dir.path().to_path_buf(), false);
        app.deletion = Some(DeleteState::Confirm(
            deletion::DeletePlan::prepare_with(path.clone(), |_| Ok(false)).unwrap(),
        ));
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.show_delete_dialog(ctx));
        let output = ctx.run(egui::RawInput::default(), |ctx| app.show_delete_dialog(ctx));
        let button = output
            .shapes
            .iter()
            .find_map(|shape| {
                if let egui::Shape::Text(text) = &shape.shape
                    && text.galley.job.text == t!("delete.permanent_button")
                {
                    Some(text.pos + text.galley.size() * 0.5)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(path.exists());
        let _ = ctx.run(
            egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(button),
                    egui::Event::PointerButton {
                        pos: button,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: button,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ctx| app.show_delete_dialog(ctx),
        );
        assert!(matches!(app.deletion, Some(DeleteState::Working { .. })));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.deletion.is_some() || !app.enum_done {
            assert!(std::time::Instant::now() < deadline);
            app.poll_deletion();
            app.poll_enumerator();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!path.exists());
        assert!(keep.exists());
        assert!(app.grid_view.grid().find_tile_by_path(&path).is_none());
        assert!(app.grid_view.grid().find_tile_by_path(&keep).is_some());
    }

    fn make_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("iv_main_test_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn direct_image_detection_ignores_empty_folders_and_subdirectories() {
        let dir = make_test_dir("no_direct_images");
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested").join("photo.jpg"), b"fake").unwrap();
        fs::write(dir.join("notes.txt"), b"not an image").unwrap();

        assert!(!folder_has_direct_media(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_image_detection_finds_top_level_images() {
        let dir = make_test_dir("direct_images");
        fs::write(dir.join("photo.JPG"), b"fake").unwrap();

        assert!(folder_has_direct_media(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_media_detection_finds_top_level_videos() {
        let dir = make_test_dir("direct_videos");
        fs::write(dir.join("IMG_0001.MOV"), b"fake").unwrap();

        assert!(folder_has_direct_media(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn breadcrumb_segments_split_nested_path() {
        // Use a real directory tree we control so each ancestor exists and
        // tests behave the same on Windows and POSIX.
        let dir = make_test_dir("breadcrumb_nested");
        let nested = dir.join("photos").join("2025");
        fs::create_dir_all(&nested).unwrap();

        let segments = breadcrumb_segments(&nested);
        // Last segment must equal the input path; clicking it would just
        // re-open the current folder (no-op in IvApp::open_folder).
        assert_eq!(
            segments.last().map(|(_, p)| p.as_path()),
            Some(nested.as_path())
        );
        // Penultimate segment is the parent (`<dir>/photos`); clicking it
        // should navigate up one level.
        assert_eq!(
            segments.get(segments.len() - 2).map(|(_, p)| p.as_path()),
            Some(dir.join("photos").as_path())
        );
        // Labels for the last two are the directory names, not the full
        // paths.
        let labels: Vec<&str> = segments.iter().map(|(s, _)| s.as_str()).collect();
        assert!(labels.contains(&"photos"));
        assert!(labels.contains(&"2025"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn breadcrumb_segments_empty_for_empty_path() {
        assert!(breadcrumb_segments(Path::new("")).is_empty());
    }

    #[test]
    fn breadcrumb_segments_handles_single_component() {
        // A single-component relative path produces exactly one segment.
        let segments = breadcrumb_segments(Path::new("solo"));
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].0, "solo");
        assert_eq!(segments[0].1, PathBuf::from("solo"));
    }
}
