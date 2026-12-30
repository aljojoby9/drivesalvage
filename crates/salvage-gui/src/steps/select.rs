//! Step 4: browse what the scan found and tick what to recover.
//!
//! Built for very large volumes: the visible row list is rebuilt only when the view,
//! filter, search or expanded folders change, and only on-screen rows are laid out.

use super::preview::Preview;
use crate::app::{App, Step};
use crate::format;
use crate::theme::{self, Palette};
use crate::widgets::{self, callout};
use eframe::egui::{
    self, pos2, text::LayoutJob, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Rect,
    RichText, Sense, Stroke, TextEdit, TextFormat, Ui,
};
use salvage_core::{carved_name, EntryId, EntryState, FileRef, FsEntry, MountedVolume, Session};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum View {
    #[default]
    Unset,
    Volume(usize),
    Carved,
}

#[derive(Clone, Copy)]
enum Row {
    Entry { index: usize, depth: u16 },
    Carved(usize),
}

#[derive(Clone, PartialEq, Eq)]
struct RowsKey {
    view: View,
    search: String,
    show_deleted: bool,
    expanded_version: u64,
}

struct Marks {
    version: u64,
    /// Folders that contain a ticked item somewhere below them.
    partial: Rc<HashSet<(usize, EntryId)>>,
    files: u64,
    bytes: u64,
}

pub struct State {
    view: View,
    expanded: HashSet<(usize, EntryId)>,
    expanded_version: u64,
    selected: HashSet<FileRef>,
    selection_version: u64,
    search: String,
    show_deleted: bool,
    rows: Vec<Row>,
    rows_key: Option<RowsKey>,
    marks: Option<Marks>,
    preview: Option<Preview>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            view: View::Unset,
            expanded: HashSet::new(),
            expanded_version: 0,
            selected: HashSet::new(),
            selection_version: 0,
            search: String::new(),
            show_deleted: true,
            rows: Vec::new(),
            rows_key: None,
            marks: None,
            preview: None,
        }
    }
}

const SEARCH_LIMIT: usize = 200_000;
const ROW_H: f32 = 26.0;
const COL_CHECK: f32 = 28.0;
const COL_SIZE: f32 = 92.0;
const COL_DATE: f32 = 136.0;
const COL_COND: f32 = 128.0;
const INDENT: f32 = 18.0;
const CELL_GAP: f32 = 12.0;
/// Below this name width the date column gives up its space: a file is chosen by its name.
const MIN_NAME: f32 = 160.0;
/// Kept free for the name itself however deep a folder is nested.
const MIN_NAME_TEXT: f32 = 90.0;
/// The folder triangle and the gap after it.
const ARROW_W: f32 = 22.0;

impl State {
    /// What to hand to `Session::recover`. Sorted so runs are reproducible.
    pub fn selection(&self) -> Vec<FileRef> {
        let mut refs: Vec<FileRef> = self.selected.iter().copied().collect();
        refs.sort_by_key(|r| match *r {
            FileRef::Entry { volume, id } => (0, volume, id),
            FileRef::Carved { index } => (1, index, 0),
        });
        refs
    }

    /// Number of files and bytes the current selection will recover.
    pub fn summary(&mut self, session: &Session) -> (u64, u64) {
        let m = self.marks(session);
        (m.files, m.bytes)
    }

    fn touch_selection(&mut self) {
        self.selection_version += 1;
    }

    fn marks(&mut self, session: &Session) -> &Marks {
        if self
            .marks
            .as_ref()
            .is_none_or(|m| m.version != self.selection_version)
        {
            self.marks = Some(compute_marks(
                session,
                &self.selected,
                self.selection_version,
            ));
        }
        self.marks
            .get_or_insert_with(|| compute_marks(session, &self.selected, self.selection_version))
    }

    fn is_checked(&self, vol: &MountedVolume, id: EntryId) -> bool {
        vol.ancestry(id).iter().any(|e| {
            self.selected.contains(&FileRef::Entry {
                volume: vol.index,
                id: e.id,
            })
        })
    }

    fn set_entry(&mut self, vol: &MountedVolume, id: EntryId, on: bool) {
        let volume = vol.index;
        // Ticking or unticking an item overrides any choices made further down.
        self.selected.retain(|r| match *r {
            FileRef::Entry {
                volume: v,
                id: other,
            } if v == volume && other != id => !vol.ancestry(other).iter().any(|e| e.id == id),
            _ => true,
        });
        if on {
            self.selected.insert(FileRef::Entry { volume, id });
        } else if !self.selected.remove(&FileRef::Entry { volume, id }) {
            // A ticked ancestor covers this item: replace it by ticking everything on the
            // way down except the branch that leads to this item.
            let chain = vol.ancestry(id);
            if let Some(top) = chain
                .iter()
                .position(|e| self.selected.contains(&FileRef::Entry { volume, id: e.id }))
            {
                self.selected.remove(&FileRef::Entry {
                    volume,
                    id: chain[top].id,
                });
                for pair in chain[top..].windows(2) {
                    let (parent, keep_out) = (pair[0].id, pair[1].id);
                    for &i in vol.children(Some(parent)) {
                        let child = vol.entries()[i].id;
                        if child != keep_out {
                            self.selected.insert(FileRef::Entry { volume, id: child });
                        }
                    }
                }
            }
        }
        self.touch_selection();
    }
}

fn compute_marks(session: &Session, selected: &HashSet<FileRef>, version: u64) -> Marks {
    let mut partial = HashSet::new();
    let (mut files, mut bytes) = (0u64, 0u64);
    for r in selected {
        match *r {
            FileRef::Entry { volume, id } => {
                let Some(vol) = session.volumes().get(volume) else {
                    continue;
                };
                let mut covered = false;
                for e in vol.ancestry(id).iter().rev().skip(1) {
                    partial.insert((volume, e.id));
                    covered |= selected.contains(&FileRef::Entry { volume, id: e.id });
                }
                // A ticked folder further up already counts everything in it.
                let Some(e) = vol.entry(id).filter(|_| !covered) else {
                    continue;
                };
                if e.is_dir {
                    let below = vol.folder_totals(id);
                    files += below.files;
                    bytes += below.bytes;
                } else {
                    files += 1;
                    bytes += e.size;
                }
            }
            FileRef::Carved { index } => {
                if let Some(c) = session.carved().get(index) {
                    files += 1;
                    bytes += c.len;
                }
            }
        }
    }
    Marks {
        version,
        partial: Rc::new(partial),
        files,
        bytes,
    }
}

/// Whether `name` contains `query`, which is already in lower case, ignoring case. Nearly all
/// names are plain ASCII, and for those this creates no new string.
fn name_matches(name: &str, query: &str) -> bool {
    if !name.is_ascii() {
        return name.to_lowercase().contains(query);
    }
    name.as_bytes()
        .windows(query.len().max(1))
        .any(|w| w.eq_ignore_ascii_case(query.as_bytes()))
}

fn build_rows(session: &Session, key: &RowsKey, expanded: &HashSet<(usize, EntryId)>) -> Vec<Row> {
    match key.view {
        View::Unset => Vec::new(),
        View::Carved => {
            let mut idx: Vec<usize> = (0..session.carved().len()).collect();
            idx.sort_by(|&a, &b| {
                let (x, y) = (&session.carved()[a], &session.carved()[b]);
                x.extension.cmp(&y.extension).then(x.offset.cmp(&y.offset))
            });
            let query = key.search.trim().to_lowercase();
            idx.into_iter()
                .filter(|&i| {
                    query.is_empty()
                        || carved_name(&session.carved()[i])
                            .to_lowercase()
                            .contains(&query)
                })
                .map(Row::Carved)
                .collect()
        }
        View::Volume(v) => {
            let Some(vol) = session.volumes().get(v) else {
                return Vec::new();
            };
            let visible =
                |i: usize| key.show_deleted || vol.entries()[i].state != EntryState::Deleted;
            let query = key.search.trim().to_lowercase();
            if !query.is_empty() {
                return (0..vol.entries().len())
                    .filter(|&i| visible(i) && name_matches(&vol.entries()[i].name, &query))
                    .take(SEARCH_LIMIT)
                    .map(|index| Row::Entry { index, depth: 0 })
                    .collect();
            }
            let mut rows = Vec::new();
            let mut stack: Vec<(usize, u16)> = vol
                .children(None)
                .iter()
                .rev()
                .filter(|&&i| visible(i))
                .map(|&i| (i, 0))
                .collect();
            while let Some((index, depth)) = stack.pop() {
                rows.push(Row::Entry { index, depth });
                let e = &vol.entries()[index];
                if e.is_dir && expanded.contains(&(v, e.id)) {
                    stack.extend(
                        vol.children(Some(e.id))
                            .iter()
                            .rev()
                            .filter(|&&i| visible(i))
                            .map(|&i| (i, depth.saturating_add(1))),
                    );
                }
            }
            rows
        }
    }
}

pub fn ui(app: &mut App, ui: &mut Ui) {
    let p = Palette::of(ui);
    let Some(session) = app.session.clone() else {
        callout::info(ui, "Scan a drive first.");
        return;
    };
    let st = &mut app.select;

    if st.view == View::Unset {
        st.view = session
            .volumes()
            .iter()
            .find(|v| v.is_mounted())
            .map(|v| View::Volume(v.index))
            .unwrap_or(if session.carved().is_empty() {
                View::Unset
            } else {
                View::Carved
            });
    }

    ui.label(theme::title("Choose files to recover", &p));
    ui.add_space(2.0);
    ui.label(theme::subtitle(
        "Tick files or whole folders. Click a name to preview a picture. Deleted files are shown in italics.",
        &p,
    ));
    ui.add_space(12.0);

    // Toolbar
    ui.horizontal(|ui| {
        ui.add(
            TextEdit::singleline(&mut st.search)
                .hint_text("Search by name")
                .desired_width(260.0),
        );
        if !st.search.is_empty() && ui.button("Clear").clicked() {
            st.search.clear();
        }
        ui.add_space(12.0);
        ui.checkbox(&mut st.show_deleted, "Show deleted files");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Select none").clicked() {
                st.selected.clear();
                st.touch_selection();
            }
            if ui
                .button("Select all")
                .on_hover_text("Tick everything in this list, or only the matches while searching")
                .clicked()
            {
                // While searching, "all" means what the search shows.
                let searching = !st.search.trim().is_empty();
                match st.view {
                    View::Volume(v) if searching => {
                        if let Some(vol) = session.volumes().get(v) {
                            let shown = st.rows.iter().filter_map(|r| match *r {
                                Row::Entry { index, .. } => Some(vol.entries().get(index)?),
                                Row::Carved(_) => None,
                            });
                            st.selected.extend(shown.filter(|e| !e.is_dir).map(|e| {
                                FileRef::Entry {
                                    volume: v,
                                    id: e.id,
                                }
                            }));
                        }
                    }
                    View::Carved if searching => {
                        st.selected.extend(st.rows.iter().filter_map(|r| match *r {
                            Row::Carved(index) => Some(FileRef::Carved { index }),
                            Row::Entry { .. } => None,
                        }));
                    }
                    View::Volume(v) => {
                        if let Some(vol) = session.volumes().get(v) {
                            for &i in vol.children(None) {
                                let e = &vol.entries()[i];
                                if st.show_deleted || e.state != EntryState::Deleted {
                                    st.selected.insert(FileRef::Entry {
                                        volume: v,
                                        id: e.id,
                                    });
                                }
                            }
                        }
                    }
                    View::Carved => st
                        .selected
                        .extend((0..session.carved().len()).map(|index| FileRef::Carved { index })),
                    View::Unset => {}
                }
                st.touch_selection();
            }
        });
    });
    ui.add_space(8.0);

    let key = RowsKey {
        view: st.view,
        search: st.search.clone(),
        show_deleted: st.show_deleted,
        expanded_version: st.expanded_version,
    };
    if st.rows_key.as_ref() != Some(&key) {
        st.rows = build_rows(&session, &key, &st.expanded);
        st.rows_key = Some(key);
    }
    let (files, bytes) = st.summary(&session);

    let footer_h = 52.0;
    let body_h = (ui.available_height() - footer_h).max(120.0);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(vec2(220.0, body_h), Layout::top_down(Align::Min), |ui| {
            sources_list(ui, &p, st, &session);
            if let Some(preview) = &mut st.preview {
                ui.add_space(10.0);
                preview.ui(ui, &p);
            }
        });
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), body_h),
            Layout::top_down(Align::Min),
            |ui| {
                widgets::card(ui, |ui| {
                    ui.set_min_height(body_h - 30.0);
                    table(ui, &p, st, &session, body_h - 70.0);
                });
            },
        );
    });

    ui.add_space(8.0);
    let mut go = false;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "{} selected ({})",
                files_word(files),
                format::size(bytes)
            ))
            .strong(),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_enabled_ui(files > 0, |ui| {
                if widgets::primary_button(ui, "Recover selected files").clicked() {
                    go = true;
                }
            });
        });
    });
    if go {
        app.go(Step::Recover);
    }
}

fn sources_list(ui: &mut Ui, p: &Palette, st: &mut State, session: &Session) {
    ui.label(theme::section("Found on the drive", p));
    ui.add_space(6.0);
    let mut entries: Vec<(View, String)> = session
        .volumes()
        .iter()
        .filter(|v| v.is_mounted())
        .map(|v| {
            (
                View::Volume(v.index),
                format!("{}\n{}", v.display_name(), files_word(v.totals().files)),
            )
        })
        .collect();
    if !session.carved().is_empty() {
        let n = session.carved().len() as u64;
        entries.push((
            View::Carved,
            format!("Found by deep scan\n{}", files_word(n)),
        ));
    }
    ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
        ui.set_width(220.0);
        for (view, text) in entries {
            let button =
                egui::Button::selectable(st.view == view, text).min_size(vec2(220.0, 44.0));
            if ui.add(button).clicked() {
                st.view = view;
            }
            ui.add_space(4.0);
        }
    });
}

/// A checkbox painted to fit the row exactly; egui's own enforces a larger minimum size.
fn tick_box(
    ui: &mut Ui,
    p: &Palette,
    cell: Rect,
    id: egui::Id,
    checked: bool,
    mixed: bool,
    name: &str,
) -> bool {
    let response = ui.interact(cell, id, Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, checked, name));
    let bx = Rect::from_center_size(cell.center(), vec2(16.0, 16.0));
    let (fill, stroke) = if checked || mixed {
        (p.accent, Stroke::NONE)
    } else {
        (
            p.surface,
            Stroke::new(1.0, if response.hovered() { p.text } else { p.muted }),
        )
    };
    let painter = ui.painter();
    painter.rect(
        bx,
        CornerRadius::same(3),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    let c = bx.center();
    if checked {
        let pts = vec![
            c + vec2(-4.0, 0.5),
            c + vec2(-1.0, 3.5),
            c + vec2(4.5, -3.5),
        ];
        painter.add(egui::Shape::line(pts, Stroke::new(2.0, p.on_accent)));
    } else if mixed {
        painter.line_segment(
            [c + vec2(-4.0, 0.0), c + vec2(4.0, 0.0)],
            Stroke::new(2.0, p.on_accent),
        );
    }
    response.clicked()
}

fn files_word(n: u64) -> String {
    format!(
        "{} {}",
        format::count(n),
        if n == 1 { "file" } else { "files" }
    )
}

/// Fixed column rectangles for one row, so header and rows always line up.
struct Columns {
    check: Rect,
    name: Rect,
    size: Rect,
    /// `None` when the window is too narrow to show it beside a readable name.
    date: Option<Rect>,
    cond: Rect,
}

fn date_fits(row_width: f32) -> bool {
    row_width - COL_CHECK - COL_SIZE - COL_DATE - COL_COND - CELL_GAP >= MIN_NAME
}

fn indent(depth: u16, name_width: f32) -> f32 {
    let most = (name_width - ARROW_W - MIN_NAME_TEXT).max(0.0);
    (f32::from(depth) * INDENT).min(most)
}

fn columns(row: Rect, show_date: bool) -> Columns {
    let (top, bottom) = (row.top(), row.bottom());
    let span =
        |left: f32, right: f32| Rect::from_min_max(pos2(left, top), pos2(right.max(left), bottom));
    let cond_left = row.right() - COL_COND;
    let date_left = cond_left - if show_date { COL_DATE } else { 0.0 };
    let size_left = date_left - COL_SIZE;
    Columns {
        check: span(row.left(), row.left() + COL_CHECK),
        name: span(row.left() + COL_CHECK, size_left - CELL_GAP),
        size: span(size_left, date_left - CELL_GAP * 2.0),
        date: show_date.then(|| span(date_left, cond_left - CELL_GAP)),
        cond: span(cond_left, row.right()),
    }
}

fn text_at(ui: &Ui, rect: Rect, text: &str, color: Color32, align: Align2) {
    widgets::paint_clipped(
        ui.painter(),
        rect,
        text,
        FontId::proportional(14.5),
        color,
        align,
    );
}

fn header(ui: &mut Ui, p: &Palette, name: &str, show_date: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let cols = columns(rect, show_date);
    let font = FontId::proportional(13.0);
    let titles = [
        (Some(cols.name), name, Align2::LEFT_CENTER),
        (Some(cols.size), "Size", Align2::RIGHT_CENTER),
        (cols.date, "Modified", Align2::LEFT_CENTER),
        (Some(cols.cond), "Condition", Align2::LEFT_CENTER),
    ];
    for (r, text, align) in titles {
        let Some(r) = r else { continue };
        widgets::paint_clipped(ui.painter(), r, text, font.clone(), p.muted, align);
    }
    ui.painter().line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, p.border),
    );
    ui.add_space(2.0);
}

/// How likely a file is to come back whole, in one or two words.
fn condition(p: &Palette, vol: &MountedVolume, e: &FsEntry) -> (&'static str, Color32) {
    if e.is_dir {
        return match e.state {
            EntryState::Active => ("OK", p.ok),
            EntryState::Deleted => ("Deleted", p.warn),
            EntryState::Orphaned => ("Folder lost", p.warn),
        };
    }
    let overwritten = vol.overwritten_bytes(e.id);
    if overwritten > 0 && overwritten >= e.size {
        ("Overwritten", p.bad)
    } else if overwritten > 0 {
        ("Partly overwritten", p.bad)
    } else if vol.damaged_bytes(e.id) + vol.missing_bytes(e.id) > 0 {
        ("Damaged", p.bad)
    } else if e.location_uncertain {
        ("Deleted, uncertain", p.warn)
    } else {
        match e.state {
            EntryState::Active => ("OK", p.ok),
            EntryState::Deleted => ("Deleted", p.warn),
            EntryState::Orphaned => ("Folder lost", p.warn),
        }
    }
}

/// The clickable area behind a file name, which opens the preview.
fn name_button(
    ui: &Ui,
    p: &Palette,
    rect: Rect,
    id: egui::Id,
    active: bool,
    name: &str,
) -> egui::Response {
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Preview {name}"))
    });
    if active {
        ui.painter().rect_filled(
            rect.expand2(vec2(4.0, 0.0)),
            CornerRadius::same(4),
            p.accent_soft,
        );
    }
    response
}

fn table(ui: &mut Ui, p: &Palette, st: &mut State, session: &Arc<Session>, height: f32) {
    let searching = !st.search.trim().is_empty();
    // Decided once, so the header and every row agree.
    let show_date = date_fits(ui.available_width());
    header(
        ui,
        p,
        if searching {
            "Name (with folder)"
        } else {
            "Name"
        },
        show_date,
    );
    if st.rows.is_empty() {
        ui.add_space(20.0);
        ui.label(theme::muted(
            if searching {
                "Nothing matches your search."
            } else {
                "Nothing to show here."
            },
            p,
        ));
        return;
    }
    if searching && st.rows.len() >= SEARCH_LIMIT {
        ui.label(theme::muted(
            format!(
                "Showing the first {} matches. Type more to narrow it down.",
                format::count(SEARCH_LIMIT as u64)
            ),
            p,
        ));
    }

    let partial = st.marks(session).partial.clone();
    let mut toggle: Option<(Row, bool)> = None;
    let mut expand: Option<(usize, EntryId)> = None;
    // Taken rather than copied: this runs every frame and the list can be very long.
    let rows = std::mem::take(&mut st.rows);
    let mut open: Option<(FileRef, String)> = None;

    egui::ScrollArea::vertical()
        .id_salt(("files", format!("{:?}", st.view)))
        .auto_shrink([false, false])
        .max_height(height.max(80.0))
        .show_rows(ui, ROW_H, rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in &rows[range] {
                let (rect, mut response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                if response.hovered() {
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(4), p.surface_alt);
                }
                let cols = columns(rect, show_date);
                let previewed = st.preview.as_ref().map(|v| v.file);
                match *row {
                    Row::Entry { index, depth } => {
                        let View::Volume(v) = st.view else { continue };
                        let Some(vol) = session.volumes().get(v) else {
                            continue;
                        };
                        let e = &vol.entries()[index];
                        let checked = st.is_checked(vol, e.id);
                        let mixed = !checked && e.is_dir && partial.contains(&(v, e.id));
                        let id = ui.scope_id().with(("tick", v, index));
                        if tick_box(ui, p, cols.check, id, checked, mixed, &e.name) {
                            toggle = Some((*row, !checked));
                        }

                        let indent = if searching {
                            0.0
                        } else {
                            indent(depth, cols.name.width())
                        };
                        let arrow = Rect::from_min_size(
                            cols.name.left_top() + vec2(indent, 0.0),
                            vec2(18.0, ROW_H),
                        );
                        let label_rect = Rect::from_min_max(
                            pos2(
                                (arrow.left() + ARROW_W).min(cols.name.right()),
                                cols.name.top(),
                            ),
                            cols.name.right_bottom(),
                        );
                        if e.is_dir && !searching {
                            let id = ui.scope_id().with(("row", v, index));
                            let open = st.expanded.contains(&(v, e.id));
                            let name = ui.interact(arrow.union(label_rect), id, Sense::click());
                            disclosure(ui, p, arrow, open);
                            if name.clicked() {
                                expand = Some((v, e.id));
                            }
                            response |= name;
                        }
                        if !e.is_dir {
                            let file = FileRef::Entry {
                                volume: v,
                                id: e.id,
                            };
                            let id = ui.scope_id().with(("open", v, index));
                            let active = previewed == Some(file);
                            let name = name_button(ui, p, label_rect, id, active, &e.name);
                            if name.clicked() {
                                open = Some((file, e.name.clone()));
                            }
                            response |= name;
                        }
                        let shown = if searching {
                            vol.path_of(e.id)
                        } else {
                            e.name.clone()
                        };
                        let shown = if e.is_dir { format!("{shown}/") } else { shown };
                        let deleted = e.state == EntryState::Deleted;
                        let cut = name_text(
                            ui,
                            label_rect,
                            &shown,
                            if deleted { p.muted } else { p.text },
                            deleted,
                        );

                        if !e.is_dir {
                            text_at(
                                ui,
                                cols.size,
                                &format::size(e.size),
                                p.text,
                                Align2::RIGHT_CENTER,
                            );
                        }
                        date_cell(ui, p, cols.date, e.modified);
                        hover_details(response, &shown, cut, e.modified.filter(|_| !show_date));
                        let (cond, color) = condition(p, vol, e);
                        text_at(ui, cols.cond, cond, color, Align2::LEFT_CENTER);
                    }
                    Row::Carved(i) => {
                        let Some(c) = session.carved().get(i) else {
                            continue;
                        };
                        let checked = st.selected.contains(&FileRef::Carved { index: i });
                        let name = carved_name(c);
                        let id = ui.scope_id().with(("tick-carved", i));
                        if tick_box(ui, p, cols.check, id, checked, false, &name) {
                            toggle = Some((*row, !checked));
                        }
                        let file = FileRef::Carved { index: i };
                        let id = ui.scope_id().with(("open-carved", i));
                        let active = previewed == Some(file);
                        let button = name_button(ui, p, cols.name, id, active, &name);
                        if button.clicked() {
                            open = Some((file, name.clone()));
                        }
                        response |= button;
                        let cut = name_text(ui, cols.name, &name, p.text, false);
                        date_cell(ui, p, cols.date, c.taken);
                        hover_details(response, &name, cut, c.taken.filter(|_| !show_date));
                        text_at(
                            ui,
                            cols.size,
                            &format::size(c.len),
                            p.text,
                            Align2::RIGHT_CENTER,
                        );
                        let (cond, color) = if session.bad_map().overlaps(c.offset, c.len) {
                            ("Damaged", p.bad)
                        } else if c.exact_length {
                            ("OK", p.ok)
                        } else {
                            ("Size estimated", p.warn)
                        };
                        text_at(ui, cols.cond, cond, color, Align2::LEFT_CENTER);
                    }
                }
            }
        });

    st.rows = rows;
    if let Some((file, name)) = open {
        st.preview = Some(Preview::open(ui.ctx(), session.clone(), file, &name));
    }
    if let Some((v, id)) = expand {
        if !st.expanded.remove(&(v, id)) {
            st.expanded.insert((v, id));
        }
        st.expanded_version += 1;
    }
    if let Some((row, on)) = toggle {
        match row {
            Row::Entry { index, .. } => {
                if let View::Volume(v) = st.view {
                    if let Some(vol) = session.volumes().get(v) {
                        let id = vol.entries()[index].id;
                        st.set_entry(vol, id, on);
                    }
                }
            }
            Row::Carved(index) => {
                let r = FileRef::Carved { index };
                if on {
                    st.selected.insert(r);
                } else {
                    st.selected.remove(&r);
                }
                st.touch_selection();
            }
        }
    }
}

fn date_cell(ui: &Ui, p: &Palette, cell: Option<Rect>, date: Option<i64>) {
    if let (Some(cell), Some(date)) = (cell, date) {
        let text = format::date_time(date);
        text_at(ui, cell, &text, p.muted, Align2::LEFT_CENTER);
    }
}

/// Offers what the row had no room for: the rest of the name, and the date. The name lies on
/// top of the row and takes the pointer, so `row` must include the name's own response.
fn hover_details(row: egui::Response, name: &str, cut: bool, hidden_date: Option<i64>) {
    if !cut && hidden_date.is_none() {
        return;
    }
    row.on_hover_ui(|ui| {
        ui.label(name);
        if let Some(date) = hidden_date {
            ui.label(format!("Modified {}", format::date_time(date)));
        }
    });
}

/// Like [`widgets::paint_clipped`] but can render italics, which marks deleted entries.
/// Returns whether the name had to be cut short.
fn name_text(ui: &Ui, rect: Rect, text: &str, color: Color32, italics: bool) -> bool {
    let format = TextFormat {
        font_id: FontId::proportional(14.5),
        color,
        italics,
        ..Default::default()
    };
    let mut job = LayoutJob::single_section(text.to_owned(), format);
    job.wrap.max_width = rect.width().max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = ui.painter().layout_job(job);
    let cut = galley.elided;
    let pos = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    ui.painter().with_clip_rect(rect).galley(pos, galley, color);
    cut
}

/// A small painted triangle: egui's default fonts lack reliable arrow glyphs.
fn disclosure(ui: &Ui, p: &Palette, rect: Rect, open: bool) {
    let c = rect.center();
    let pts = if open {
        vec![
            c + vec2(-4.5, -2.5),
            c + vec2(4.5, -2.5),
            c + vec2(0.0, 3.5),
        ]
    } else {
        vec![
            c + vec2(-2.5, -4.5),
            c + vec2(3.5, 0.0),
            c + vec2(-2.5, 4.5),
        ]
    };
    ui.painter()
        .add(egui::Shape::convex_polygon(pts, p.muted, Stroke::NONE));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Row widths measured in the smallest window the app allows and in the size it opens at.
    const SMALLEST: f32 = 420.0;
    const NORMAL: f32 = 600.0;

    fn row(width: f32) -> Rect {
        Rect::from_min_size(pos2(500.0, 100.0), vec2(width, ROW_H))
    }

    #[test]
    fn names_stay_readable_at_every_window_width() {
        for width in SMALLEST as u32..=2000 {
            let width = width as f32;
            let cols = columns(row(width), date_fits(width));
            assert!(cols.name.width() >= MIN_NAME, "row {width}");
            for depth in [0, 1, 5, 40, u16::MAX] {
                let text = cols.name.width() - indent(depth, cols.name.width()) - ARROW_W;
                assert!(text >= MIN_NAME_TEXT, "row {width}, depth {depth}");
            }
        }
    }

    #[test]
    fn date_shows_at_the_normal_size_and_columns_never_overlap() {
        assert!(date_fits(NORMAL));
        assert!(!date_fits(SMALLEST));
        for width in [SMALLEST, NORMAL, 1400.0] {
            let row = row(width);
            let cols = columns(row, date_fits(width));
            let cells = [
                Some(cols.check),
                Some(cols.name),
                Some(cols.size),
                cols.date,
                Some(cols.cond),
            ];
            let cells: Vec<Rect> = cells.into_iter().flatten().collect();
            assert!(cells.windows(2).all(|c| c[0].right() <= c[1].left()));
            assert_eq!(cols.cond.right(), row.right());
        }
    }
}
