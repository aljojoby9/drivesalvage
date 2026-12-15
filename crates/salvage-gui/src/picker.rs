//! Native file/folder dialogs that do not freeze the window while open.

use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

pub struct Picker {
    rx: Receiver<Option<PathBuf>>,
}

impl Picker {
    pub fn folder(ctx: &egui::Context, title: &str) -> Self {
        let title = title.to_owned();
        Self::run(ctx, move || {
            rfd::FileDialog::new().set_title(title).pick_folder()
        })
    }

    pub fn disk_image(ctx: &egui::Context) -> Self {
        Self::run(ctx, || {
            rfd::FileDialog::new()
                .set_title("Open a disk image")
                .add_filter("Raw disk images", &["img", "dd", "bin", "raw", "iso"])
                .add_filter("All files", &["*"])
                .pick_file()
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn run(ctx: &egui::Context, dialog: impl FnOnce() -> Option<PathBuf> + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("file-dialog".into())
            .spawn(move || {
                let _ = tx.send(dialog());
                repaint.request_repaint();
            });
        if let Err(e) = spawned {
            log::error!("could not start file dialog thread: {e}");
        }
        Self { rx }
    }

    // AppKit only allows dialogs on the main thread, where it runs its own modal loop.
    #[cfg(target_os = "macos")]
    fn run(
        _ctx: &egui::Context,
        dialog: impl FnOnce() -> Option<PathBuf> + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        let _ = tx.send(dialog());
        Self { rx }
    }

    /// `Some(choice)` once the dialog has closed; the inner `None` means it was dismissed.
    pub fn poll(&self) -> Option<Option<PathBuf>> {
        match self.rx.try_recv() {
            Ok(choice) => Some(choice),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
        }
    }
}
