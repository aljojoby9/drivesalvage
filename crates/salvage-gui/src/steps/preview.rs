//! Shows the picture behind the clicked row, so people can tell files apart before
//! recovering them. Deep-scan finds have no names, which makes this the only way.

use crate::tasks::Task;
use crate::theme::{self, Palette};
use crate::widgets;
use eframe::egui::{self, vec2, Color32, ColorImage, RichText, TextureHandle, TextureOptions, Ui};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use salvage_core::{FileRef, SalvageError, Session};
use std::io::Cursor;
use std::sync::Arc;

/// Larger pictures are not previewed; the drive may be slow and the user is only browsing.
const MAX_FILE: usize = 48 << 20;
const MAX_SIDE: u32 = 30_000;
const MAX_MEMORY: u64 = 512 << 20;
/// Twice the size on screen, so it stays sharp on high-density displays.
const THUMB: u32 = 440;
const WIDTH: f32 = 220.0;

enum Content {
    Loading(Task<(), Result<ColorImage, &'static str>>),
    Picture(TextureHandle),
    Text(&'static str),
}

pub struct Preview {
    pub file: FileRef,
    name: String,
    content: Content,
}

fn can_show(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e).to_lowercase();
    matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "tif" | "tiff"
    )
}

/// `None` when the data is not a picture that can be opened. The data is untrusted, so
/// memory and dimensions are limited; a panic in a decoder ends only the worker.
fn decode(data: Vec<u8>) -> Option<ColorImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_MEMORY);
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut picture = DynamicImage::from_decoder(decoder)
        .ok()?
        .thumbnail(THUMB, THUMB);
    if let Some(o) = orientation {
        picture.apply_orientation(o);
    }
    let rgba = picture.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

impl Preview {
    pub fn open(ctx: &egui::Context, session: Arc<Session>, file: FileRef, name: &str) -> Self {
        let content = if can_show(name) {
            Content::Loading(Task::spawn(ctx, "preview", move |_, cancel| {
                let data = session.preview(file, MAX_FILE, cancel);
                // Give the session back before the slow part: a new scan needs sole use of it.
                drop(session);
                let data = data?;
                cancel.check().map_err(SalvageError::from)?;
                Ok(if data.len() >= MAX_FILE {
                    Err("This picture is too large to preview.")
                } else {
                    decode(data).ok_or("This picture cannot be opened. It is probably damaged.")
                })
            }))
        } else {
            Content::Text("No preview for this kind of file.")
        };
        Self {
            file,
            name: name.to_owned(),
            content,
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Content::Loading(task) = &mut self.content else {
            return;
        };
        let Some(result) = task.poll(|_| {}) else {
            return;
        };
        self.content = match result {
            Ok(Ok(image)) => {
                Content::Picture(ctx.load_texture("preview", image, TextureOptions::LINEAR))
            }
            Ok(Err(reason)) => Content::Text(reason),
            Err(e) => {
                log::warn!("preview of {} failed: {e:?}", self.name);
                Content::Text("This file could not be read.")
            }
        };
    }

    pub fn ui(&mut self, ui: &mut Ui, p: &Palette) {
        self.poll(ui.ctx());
        ui.label(theme::section("Preview", p));
        ui.add_space(4.0);
        match &self.content {
            Content::Loading(_) => {
                ui.spinner();
            }
            Content::Picture(texture) => {
                let size = texture.resolution_vec2();
                let room = vec2(WIDTH, ui.available_height().clamp(60.0, WIDTH));
                let scale = (room.x / size.x).min(room.y / size.y).min(1.0);
                ui.add(
                    egui::Image::new((texture.id(), size * scale))
                        .bg_fill(Color32::TRANSPARENT)
                        .alt_text(format!("Preview of {}", self.name)),
                );
            }
            Content::Text(text) => {
                widgets::wrapped(ui, RichText::new(*text).color(p.muted));
            }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        if let Content::Loading(task) = &self.content {
            task.cancel.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_pictures_and_rejects_damage() {
        let mut png = Vec::new();
        DynamicImage::new_rgb8(900, 300)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(decode(png.clone()).unwrap().resolution(), [440, 147]);
        assert!(decode(png[..png.len() / 2].to_vec()).is_none());
        assert!(decode(vec![0; 5000]).is_none());
        assert!(decode(Vec::new()).is_none());
    }
}
