//! Hush: paste a screenshot and it finds the emails, phone numbers, card numbers and keys in it
//! and hides them. Drag over anything else to hide it too, tune the look, then copy or save.
//! Everything stays on this machine: the OCR is ocrs, a pure-Rust engine with its models built in.
//!
//! ```sh
//! cargo run --release                                       # the window
//! cargo run -- --snap out/found.png --scene found --scale 2 # a PNG, no window
//! cargo run -- --scan screenshot.png                        # print what it would hide
//! cargo test
//! ```

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ocr;
mod redact;
mod scan;
mod worker;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use rune::prefs::Prefs;
use rune::{
    AppSpec, Chord, ClipboardContent, ClipboardImage, Color, Cursor, Cx, Drag, El,
    FileDialogOptions, Icon, Key, KeyEvent, Phase, Pixels, PointerPress, ScrollSpec, Shadow,
    SystemMaterial, TextStyle, Transition, Tx, WindowBackdrop, WindowOptions, col, el, icon, row,
    spacer, text,
};
use rune_kit::{
    Button, ButtonMetrics, ButtonVariant, BySize, IconButton, IconButtonMetrics, IconButtonVariant,
    Keybind, Kit, MenuItem, PaletteFocus, PaletteSeed, SegmentedControl, SegmentedMetrics, Slider,
    Spinner, context_menu, glyphs,
};

use ocr::Finding;
use redact::{Picture, Rect, Style};
use scan::Kind;
use worker::{Done, Job, Source, Target, Worker};

static SAMPLE: &[u8] = include_bytes!("../assets/sample.png");

static COPY: LazyLock<Chord> = LazyLock::new(|| Chord::parse("mod+c").expect("chord"));
static SAVE: LazyLock<Chord> = LazyLock::new(|| Chord::parse("mod+s").expect("chord"));
static OPEN: LazyLock<Chord> = LazyLock::new(|| Chord::parse("mod+o").expect("chord"));
static UNDO: LazyLock<Chord> = LazyLock::new(|| Chord::parse("mod+z").expect("chord"));

const IMAGE_TYPES: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif"];
const SIDE_W: f32 = 272.0;
/// The picture panel's gap to the window's top, right and bottom edges.
const INSET: f32 = 8.0;
const PANEL_PAD: f32 = 32.0;
const ABOUT: &str = "Emails, phone numbers, cards, IBANs, CPR numbers, IP addresses and keys are found and hidden on this computer. Nothing is uploaded.";
const FLASH_SECS: f64 = 1.5;
const PREFS_ID: &str = "dev.hush";
/// How much of the page colour frosts the blurred desktop: about 30% where the system material
/// carries its own tint (macOS, Windows), more over Wayland's untinted compositor blur.
const FROST: f32 = 0.3;
const FROST_UNTINTED: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Mark {
    id: u64,
    rect: Rect,
    kind: Option<Kind>,
    /// Left visible on purpose: listed, but not hidden in the picture or the export.
    shown: bool,
}

struct Region {
    mark: Mark,
    patch: Pixels,
}

struct Doc {
    seq: u64,
    pic: Picture,
    base: Pixels,
    name: String,
    regions: Vec<Region>,
    /// What the list shows of each finding, masked, by mark id.
    previews: HashMap<u64, String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scan {
    Idle,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Flash {
    Copied,
    Saved,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    Idle,
    Draw { from: [f32; 2], to: [f32; 2] },
    Move { id: u64, from: Rect, moved: bool },
    Resize { id: u64, from: Rect, moved: bool },
}

struct App {
    doc: Option<Doc>,
    scan: Scan,
    style: Style,
    strength: f32,
    selected: Option<u64>,
    /// The area under the pointer, on the picture or as a row in the list.
    hover: Option<u64>,
    gesture: Gesture,
    draft: Pixels,
    undo: Vec<Vec<Mark>>,
    next_id: u64,
    seq: u64,
    worker: Option<Worker>,
    flash: Option<(Flash, f64)>,
    notice: Option<String>,
    drop_hover: bool,
    translucent: bool,
    prefs: Prefs,
    menu_at: Option<PointerPress>,
    /// Scenes set this to render the translucent look headless, where nothing blurs the desktop.
    assume_blur: bool,
}

impl App {
    fn new() -> App {
        App {
            doc: None,
            scan: Scan::Idle,
            style: Style::Blur,
            strength: 0.5,
            selected: None,
            hover: None,
            gesture: Gesture::Idle,
            draft: Pixels::new(),
            undo: Vec::new(),
            next_id: 1,
            seq: 0,
            worker: None,
            flash: None,
            notice: None,
            drop_hover: false,
            translucent: true,
            prefs: Prefs::memory(),
            menu_at: None,
            assume_blur: false,
        }
    }

    /// The window's first state, with the translucency setting from the last session.
    fn launch() -> App {
        let prefs = Prefs::open(PREFS_ID);
        App {
            translucent: prefs.get("translucent").unwrap_or(true),
            prefs,
            ..App::new()
        }
    }

    fn toggle_translucent(&mut self) {
        self.translucent = !self.translucent;
        self.menu_at = None;
        if let Err(e) = self.prefs.set("translucent", &self.translucent) {
            self.notice = Some(format!("Couldn't save the setting: {e}"));
        }
    }

    fn open(&mut self, source: Source) {
        self.seq += 1;
        self.notice = None;
        if let Some(w) = &self.worker {
            w.send(Job::Open {
                seq: self.seq,
                source,
            });
        }
    }

    fn paste(&mut self, content: &ClipboardContent) {
        if let Some(image) = content.image() {
            self.open(Source::Bytes(image.png().to_vec()));
        } else if let Some(path) = content.files().first() {
            self.open(Source::Path(path.clone()));
        }
    }

    fn ask_open(&mut self, tx: &mut Tx) {
        let options = FileDialogOptions {
            title: "Open image".into(),
            ..Default::default()
        }
        .filter("Images", IMAGE_TYPES);
        tx.open_file(options, |s: &mut App, result, _tx| match result {
            Ok(Some(path)) => s.open(Source::Path(path)),
            Ok(None) => {}
            Err(e) => {
                s.notice = Some(format!(
                    "No file dialog here ({e}). Paste or drop an image instead."
                ))
            }
        });
    }

    fn show(&mut self, seq: u64, pic: Picture, name: String) {
        let base = Pixels::from_shared(pic.w, pic.h, pic.rgba.clone());
        self.doc = Some(Doc {
            seq,
            pic,
            base,
            name,
            regions: Vec::new(),
            previews: HashMap::new(),
        });
        self.selected = None;
        self.hover = None;
        self.gesture = Gesture::Idle;
        self.undo.clear();
    }

    fn apply(&mut self, done: Done, now: f64, tx: &mut Tx) {
        let current = |seq: u64, s: &App| seq == s.seq;
        match done {
            Done::Opened { seq, pic, name } if current(seq, self) => {
                self.show(seq, pic, name);
                self.scan = Scan::Running;
            }
            Done::Scanned { seq, found } if current(seq, self) => {
                self.add_found(found);
                self.scan = Scan::Done;
            }
            Done::Failed { seq, error } if current(seq, self) => match self.doc {
                Some(_) => {
                    self.scan = Scan::Failed;
                    self.notice = Some(format!("Scan failed: {error}"));
                }
                None => self.notice = Some("That doesn't look like an image".into()),
            },
            Done::Copied { png } => match ClipboardImage::from_png(png) {
                Some(image) => {
                    tx.copy_rich(ClipboardContent::default().with_image(image));
                    self.flash(Flash::Copied, now, tx);
                }
                None => self.notice = Some("The image is too large for the clipboard".into()),
            },
            Done::Saved { path } => {
                self.flash(Flash::Saved, now, tx);
                self.notice = Some(format!("Saved to {}", path.display()));
            }
            Done::ExportFailed { error } => self.notice = Some(format!("Couldn't save: {error}")),
            _ => {}
        }
    }

    fn flash(&mut self, flash: Flash, now: f64, tx: &mut Tx) {
        self.flash = Some((flash, now + FLASH_SECS));
        tx.wake_after(Duration::from_secs_f64(FLASH_SECS));
    }

    fn add_found(&mut self, found: Vec<Finding>) {
        for f in found {
            let id = self.push_region(f.rect, Some(f.kind));
            if let Some(doc) = &mut self.doc {
                doc.previews.insert(id, f.kind.preview(&f.text));
            }
        }
    }

    fn push_region(&mut self, rect: Rect, kind: Option<Kind>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let (style, strength) = (self.style, self.strength);
        if let Some(doc) = &mut self.doc {
            let region = Region {
                mark: Mark {
                    id,
                    rect,
                    kind,
                    shown: false,
                },
                patch: Pixels::new(),
            };
            render(&doc.pic, rect, &region.patch, style, strength);
            doc.regions.push(region);
        }
        id
    }

    fn refresh(&mut self) {
        let (style, strength) = (self.style, self.strength);
        if let Some(doc) = &self.doc {
            for r in &doc.regions {
                render(&doc.pic, r.mark.rect, &r.patch, style, strength);
            }
        }
    }

    fn set_style(&mut self, style: Style) {
        self.style = style;
        self.refresh();
    }

    fn set_strength(&mut self, strength: f32) {
        self.strength = strength;
        self.refresh();
    }

    fn marks(&self) -> Vec<Mark> {
        self.doc
            .iter()
            .flat_map(|d| d.regions.iter().map(|r| r.mark))
            .collect()
    }

    fn checkpoint(&mut self) {
        let marks = self.marks();
        self.undo.push(marks);
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
    }

    fn undo(&mut self) {
        let Some(marks) = self.undo.pop() else { return };
        let (style, strength) = (self.style, self.strength);
        let Some(doc) = &mut self.doc else { return };
        doc.regions = marks
            .into_iter()
            .map(|mark| {
                let patch = Pixels::new();
                render(&doc.pic, mark.rect, &patch, style, strength);
                Region { mark, patch }
            })
            .collect();
        self.selected = self
            .selected
            .filter(|id| doc.regions.iter().any(|r| r.mark.id == *id));
    }

    fn remove(&mut self, id: u64) {
        self.checkpoint();
        if let Some(doc) = &mut self.doc {
            doc.regions.retain(|r| r.mark.id != id);
        }
        self.selected = None;
        self.hover = self.hover.filter(|h| *h != id);
    }

    fn toggle_shown(&mut self, id: u64) {
        self.checkpoint();
        if let Some(r) = self
            .doc
            .as_mut()
            .and_then(|d| d.regions.iter_mut().find(|r| r.mark.id == id))
        {
            r.mark.shown = !r.mark.shown;
        }
    }

    fn hover_mark(&mut self, id: u64, inside: bool) {
        if inside {
            self.hover = Some(id);
        } else if self.hover == Some(id) {
            self.hover = None;
        }
    }

    /// The areas that get hidden: every one not left visible on purpose.
    fn hidden_rects(&self) -> Vec<Rect> {
        self.doc
            .iter()
            .flat_map(|d| d.regions.iter())
            .filter(|r| !r.mark.shown)
            .map(|r| r.mark.rect)
            .collect()
    }

    fn set_rect(&mut self, id: u64, rect: Rect) {
        let (style, strength) = (self.style, self.strength);
        let Some(doc) = &mut self.doc else { return };
        if let Some(r) = doc.regions.iter_mut().find(|r| r.mark.id == id) {
            r.mark.rect = rect;
            render(&doc.pic, rect, &r.patch, style, strength);
        }
    }

    fn image_size(&self) -> (f32, f32) {
        self.doc
            .as_ref()
            .map_or((0.0, 0.0), |d| (d.pic.w as f32, d.pic.h as f32))
    }

    fn rect_of(&self, id: u64) -> Option<Rect> {
        self.doc
            .as_ref()?
            .regions
            .iter()
            .find(|r| r.mark.id == id)
            .map(|r| r.mark.rect)
    }

    /// A drag on the picture's empty space draws a new area to hide, previewed as it grows.
    fn draw(&mut self, d: &Drag, k: f32) {
        let (w, h) = self.image_size();
        let at = [(d.x / k).clamp(0.0, w), (d.y / k).clamp(0.0, h)];
        match d.phase {
            Phase::Down => {
                self.selected = None;
                self.gesture = Gesture::Draw { from: at, to: at };
            }
            Phase::Move => {
                let Gesture::Draw { from, .. } = self.gesture else {
                    return;
                };
                self.gesture = Gesture::Draw { from, to: at };
                if let Some(doc) = &self.doc {
                    render(
                        &doc.pic,
                        Rect::spanning(from, at),
                        &self.draft,
                        self.style,
                        self.strength,
                    );
                }
            }
            Phase::Up => {
                if let Gesture::Draw { from, to } = self.gesture {
                    let rect = Rect::spanning(from, to);
                    if !d.cancelled() && rect.w * k >= 6.0 && rect.h * k >= 6.0 {
                        self.checkpoint();
                        let id = self.push_region(rect, None);
                        self.selected = Some(id);
                    }
                }
                self.gesture = Gesture::Idle;
            }
        }
    }

    /// A drag on an area moves it (or, from its corner handle, resizes it); a click selects it.
    fn drag_mark(&mut self, id: u64, d: &Drag, k: f32, resize: bool) {
        let (w, h) = self.image_size();
        match d.phase {
            Phase::Down => {
                self.selected = Some(id);
                let Some(from) = self.rect_of(id) else { return };
                self.gesture = if resize {
                    Gesture::Resize {
                        id,
                        from,
                        moved: false,
                    }
                } else {
                    Gesture::Move {
                        id,
                        from,
                        moved: false,
                    }
                };
            }
            Phase::Move => {
                let (from, moved) = match self.gesture {
                    Gesture::Move { id: g, from, moved }
                    | Gesture::Resize { id: g, from, moved }
                        if g == id =>
                    {
                        (from, moved)
                    }
                    _ => return,
                };
                if !moved {
                    self.checkpoint();
                }
                let (dx, dy) = (d.dx / k, d.dy / k);
                let rect = if resize {
                    Rect::new(
                        from.x,
                        from.y,
                        (from.w + dx).max(4.0),
                        (from.h + dy).max(4.0),
                    )
                    .clamp(w, h)
                } else {
                    Rect::new(
                        (from.x + dx).clamp(0.0, w - from.w),
                        (from.y + dy).clamp(0.0, h - from.h),
                        from.w,
                        from.h,
                    )
                };
                self.gesture = if resize {
                    Gesture::Resize {
                        id,
                        from,
                        moved: true,
                    }
                } else {
                    Gesture::Move {
                        id,
                        from,
                        moved: true,
                    }
                };
                self.set_rect(id, rect);
            }
            Phase::Up => {
                if let Gesture::Move {
                    from, moved: true, ..
                }
                | Gesture::Resize {
                    from, moved: true, ..
                } = self.gesture
                    && d.cancelled()
                {
                    self.set_rect(id, from);
                    self.undo.pop();
                }
                self.gesture = Gesture::Idle;
            }
        }
    }

    fn export(&self, target: Target) {
        let (Some(doc), Some(w)) = (&self.doc, &self.worker) else {
            return;
        };
        let regions = self.hidden_rects();
        w.send(Job::Export {
            pic: doc.pic.clone(),
            regions,
            style: self.style,
            strength: self.strength,
            target,
        });
    }

    fn save(&mut self, tx: &mut Tx) {
        let Some(doc) = &self.doc else { return };
        let file_name = format!("{}-hushed.png", doc.name.replace(' ', "-").to_lowercase());
        let fallback = pictures_dir().join(&file_name);
        let options = FileDialogOptions {
            title: "Save image".into(),
            file_name: Some(file_name),
            ..Default::default()
        }
        .filter("PNG image", &["png"]);
        tx.save_file(options, move |s: &mut App, result, _tx| match result {
            Ok(Some(path)) => s.export(Target::File(path.with_extension("png"))),
            Ok(None) => {}
            Err(_) => s.export(Target::File(fallback)),
        });
    }

    fn clear(&mut self) {
        self.doc = None;
        self.seq += 1;
        self.scan = Scan::Idle;
        self.selected = None;
        self.hover = None;
        self.gesture = Gesture::Idle;
        self.undo.clear();
        self.notice = None;
    }

    /// The bundled mail screenshot, for scenes and tests; `scan` runs OCR on it right here.
    fn load_sample(&mut self, scan: bool) {
        let pic = Picture::decode(SAMPLE).expect("the bundled sample decodes");
        self.seq += 1;
        self.show(self.seq, pic.clone(), "Sample".into());
        self.scan = Scan::Running;
        if scan {
            let found = ocr::Scanner::load()
                .and_then(|s| s.find(&pic))
                .expect("the sample scans");
            self.add_found(found);
            self.scan = Scan::Done;
        }
    }

    /// The scanned sample with one finding pointed at in the list and one left visible.
    fn review(&mut self) {
        self.load_sample(true);
        let id_of = |s: &App, kind: Kind| {
            s.marks()
                .iter()
                .find(|m| m.kind == Some(kind))
                .map(|m| m.id)
        };
        self.hover = id_of(self, Kind::Card);
        if let Some(id) = id_of(self, Kind::Secret) {
            self.toggle_shown(id);
        }
    }
}

fn render(pic: &Picture, rect: Rect, into: &Pixels, style: Style, strength: f32) {
    if let Some(px) = rect.pixels(pic.w, pic.h) {
        into.set(px.2, px.3, redact::patch(pic, px, style, strength));
    }
}

fn pictures_dir() -> PathBuf {
    let home = rune::dirs::home().unwrap_or_else(|| PathBuf::from("."));
    let pictures = home.join("Pictures");
    if pictures.is_dir() { pictures } else { home }
}

fn kit(dark: bool) -> Kit {
    let hex = |h: &str| rune::color::hex(h).expect("a valid colour");
    let seed = if dark {
        PaletteSeed {
            bg: hex("#0A0A0A"),
            fg: hex("#FFFFFF"),
            accent: hex("#EDEDED"),
        }
    } else {
        PaletteSeed {
            bg: hex("#FFFFFF"),
            fg: hex("#000000"),
            accent: hex("#171717"),
        }
    };
    let mut k = Kit::from_palette_focus(seed, PaletteFocus::Ink);
    let button = ButtonMetrics {
        height: 32.0,
        padding_x: 14.0,
        radius: 10.0,
        icon: 16.0,
    };
    k.metrics.button = Some(BySize {
        regular: button,
        ..ButtonMetrics::kit(&k)
    });
    let icon_button = IconButtonMetrics {
        size: 32.0,
        radius: 10.0,
        icon: 16.0,
    };
    k.metrics.icon_button = Some(BySize {
        regular: icon_button,
        ..IconButtonMetrics::kit(&k)
    });
    k.metrics.segmented = Some(SegmentedMetrics {
        height: 32.0,
        padding_x: 14.0,
        radius: 10.0,
        inset: 3.0,
        gap: 0.0,
    });
    k
}

/// The kit for controls sitting on the frosted window: tracks and grooves as translucent steps of
/// the ink, so they read over the blur in both themes instead of as dark holes.
fn glass_kit(k: &Kit) -> Kit {
    let mut g = k.clone();
    let ink = ink(k.dark);
    g.c.layer_01 = ink.alpha(if k.dark { 0.06 } else { 0.05 });
    g.c.layer_03 = ink.alpha(if k.dark { 0.16 } else { 0.10 });
    g.c.bg_button_neutral = ink.alpha(if k.dark { 0.09 } else { 0.06 });
    g.elevation.button_neutral = Vec::new();
    if k.dark {
        g.c.bg_base = Color::WHITE.alpha(0.14);
    }
    g
}

/// The page's alpha over the desktop: frosted where something blurs what's behind the window,
/// solid where nothing would (X11, reduced transparency, or the setting off).
fn page_alpha(s: &App, cx: &Cx<App>) -> f32 {
    if !s.translucent || cx.system_reduced_transparency() {
        return 1.0;
    }
    match cx.window_backdrop() {
        WindowBackdrop::Blur => FROST_UNTINTED,
        b if b.is_active() => FROST,
        _ if cfg!(target_os = "macos") => FROST,
        _ if s.assume_blur => FROST_UNTINTED,
        _ => 1.0,
    }
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    let k = kit(cx.system_dark());
    let (ww, wh) = cx.window_size();
    let scale = cx.env().scale;
    let alpha = page_alpha(s, cx);
    let hex = |h: &str| rune::color::hex(h).expect("a valid colour");
    let ink = ink(k.dark);
    let (ground, panel_fill, panel_alpha) = if k.dark {
        (k.c.page, hex("#111111"), 0.74)
    } else {
        (hex("#F5F5F5"), Color::WHITE, 0.78)
    };
    let room = ((ww - SIDE_W - INSET).max(1.0), (wh - 2.0 * INSET).max(1.0));
    let mut panel = el()
        .key("panel")
        .w_full()
        .grow(1.0)
        .radius(16.0)
        .continuous_corners()
        .fill(panel_fill.alpha(if alpha < 1.0 { panel_alpha } else { 1.0 }))
        .border(1.0, ink.alpha(if k.dark { 0.10 } else { 0.08 }))
        .shadow(
            12.0,
            40.0,
            Color::BLACK.alpha(if k.dark { 0.35 } else { 0.08 }),
        )
        .child(match &s.doc {
            None => drop_zone(s, &glass_kit(&k)),
            Some(doc) => canvas(s, doc, &k, room, scale),
        });
    if s.drop_hover && s.doc.is_some() {
        panel = panel.child(
            el().key("drop-ring")
                .pin(Some(12.0), Some(12.0), Some(12.0), Some(12.0))
                .radius(12.0)
                .continuous_corners()
                .fill(ink.alpha(0.03))
                .border(1.5, ink.alpha(0.35))
                .border_dash(6.0, 6.0)
                .transition(Transition::opacity()),
        );
    }
    let mut root = row()
        .key("window")
        .w_full()
        .h_full()
        .fill(ground.alpha(alpha))
        .on_secondary_press(|s: &mut App, at: PointerPress, _tx: &mut Tx| s.menu_at = Some(at))
        .on_drop_files(|s: &mut App, files: &[PathBuf], _tx: &mut Tx| {
            if let Some(path) = files.first() {
                s.open(Source::Path(path.clone()));
            }
        })
        .accepts_extensions(IMAGE_TYPES)
        .on_drop_hover(|s: &mut App, over: bool, _tx: &mut Tx| s.drop_hover = over)
        .child(sidebar(s, &k))
        .child(
            col()
                .key("stage")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .pt(INSET)
                .pr(INSET)
                .pb(INSET)
                .child(panel),
        );
    if alpha < 1.0 && cfg!(target_os = "macos") {
        root = root.system_material(SystemMaterial::Popover);
    }
    let mut layer = Vec::new();
    let root = context_menu("window-menu", root, s.menu_at)
        .item(
            MenuItem::new("Translucent window")
                .key("translucent")
                .checked(s.translucent)
                .on_select(|s: &mut App| s.toggle_translucent()),
        )
        .on_close(|s: &mut App| s.menu_at = None)
        .backdrop_blur(30.0)
        .surface_fill(k.c.page.alpha(if alpha < 1.0 { 0.72 } else { 1.0 }))
        .build(&k, &mut layer);
    rune_kit::root(root, layer)
        .on_paste_content(|s: &mut App, content: &ClipboardContent, _tx: &mut Tx| s.paste(content))
}

/// The neutral ink the chrome is drawn in: white on dark, black on light.
fn ink(dark: bool) -> Color {
    if dark { Color::WHITE } else { Color::BLACK }
}

fn meta() -> TextStyle {
    TextStyle::new(12.0, 400.0)
}

fn sidebar(s: &App, page: &Kit) -> El {
    let k = &glass_kit(page);
    let name = TextStyle::new(13.0, 500.0);
    let mut head = row().key("head").h(52.0).pl(4.0).gap(8.0).center_y();
    head = match &s.doc {
        None => head.child(text("Hush").font(name).color(k.c.text_base)),
        Some(doc) => head
            .child(
                text(doc.name.clone())
                    .font(name)
                    .color(k.c.text_base)
                    .truncate()
                    .shrink()
                    .min_w(0.0)
                    .key("name"),
            )
            .child(
                text(format!("{} × {}", doc.pic.w, doc.pic.h))
                    .font(meta())
                    .color(k.c.text_muted)
                    .key("size"),
            )
            .child(spacer())
            .child(
                IconButton::new(&glyphs::CLOSE)
                    .variant(IconButtonVariant::Ghost)
                    .label("Close image")
                    .help("Close image")
                    .on_press(|s: &mut App| s.clear())
                    .build(k)
                    .key("close"),
            ),
    };
    let mut side = col()
        .key("sidebar")
        .w(SIDE_W)
        .h_full()
        .pl(16.0)
        .pr(12.0)
        .pb(16.0)
        .child(head);
    side = match &s.doc {
        None => side
            .child(
                text(ABOUT)
                    .font(meta())
                    .color(k.c.text_muted)
                    .wrap()
                    .px(4.0)
                    .key("about"),
            )
            .child(spacer()),
        Some(doc) => side.child(findings(s, doc, k)),
    };
    if let Some(n) = &s.notice {
        side = side.child(
            text(n.clone())
                .font(meta())
                .color(k.c.text_muted)
                .wrap()
                .px(4.0)
                .pb(12.0)
                .key("notice"),
        );
    }
    side.child(controls(s, k))
}

fn findings(s: &App, doc: &Doc, k: &Kit) -> El {
    let total = doc.regions.len();
    let hidden = doc.regions.iter().filter(|r| !r.mark.shown).count();
    let mut list = col().key("findings").grow(1.0).min_h(0.0);
    if total > 0 {
        list = list.child(
            row()
                .key("count-row")
                .h(28.0)
                .px(4.0)
                .center_y()
                .child(text("Hidden").font(meta()).color(k.c.text_muted))
                .child(spacer())
                .child(
                    text(format!("{hidden} of {total}"))
                        .font(meta())
                        .color(k.c.text_muted)
                        .key("count"),
                ),
        );
    }
    let mut rows = col().key("rows").gap(2.0);
    for r in &doc.regions {
        rows = rows.child(finding_row(s, doc, r, k));
    }
    let status = match s.scan {
        Scan::Running => row()
            .gap(8.0)
            .center_y()
            .child(Spinner::new().size(14.0).build(k))
            .child(
                text("Looking for details")
                    .font(meta())
                    .color(k.c.text_muted),
            ),
        Scan::Done if total == 0 => row().child(
            text("Nothing found. Drag on the picture to hide anything.")
                .font(meta())
                .color(k.c.text_muted)
                .wrap(),
        ),
        _ => row().child(
            text("Drag on the picture to hide anything else.")
                .font(meta())
                .color(k.c.text_muted)
                .wrap(),
        ),
    };
    list.child(
        col()
            .key("list")
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(rows)
            .child(status.key("status").px(4.0).pt(8.0).pb(12.0)),
    )
}

fn finding_row(s: &App, doc: &Doc, r: &Region, k: &Kit) -> El {
    let Mark {
        id,
        rect,
        kind,
        shown,
    } = r.mark;
    let ink = ink(k.dark);
    let active = s.hover == Some(id) || s.selected == Some(id);
    let name = kind.map_or("Your area", Kind::label);
    let value = doc
        .previews
        .get(&id)
        .cloned()
        .unwrap_or_else(|| format!("{:.0} × {:.0}", rect.w, rect.h));
    let mut line = row()
        .key(format!("row-{id}"))
        .h(32.0)
        .pl(4.0)
        .pr(4.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .continuous_corners()
        .fill(if active {
            ink.alpha(if k.dark { 0.09 } else { 0.07 })
        } else {
            Color::TRANSPARENT
        })
        .hover_group()
        .cursor(Cursor::Pointer)
        .label(format!("{name}, {value}"))
        .on_press(move |s: &mut App| s.selected = Some(id))
        .on_hover_change(move |s: &mut App, inside: bool, _tx: &mut Tx| s.hover_mark(id, inside))
        .child(
            text(name)
                .font(TextStyle::new(13.0, 500.0))
                .color(if shown { k.c.text_muted } else { k.c.text_base }),
        )
        .child(
            text(value)
                .font(meta())
                .color(if shown {
                    k.c.text_faint
                } else {
                    k.c.text_muted
                })
                .truncate()
                .align(rune::Align::End)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            row_button(
                "eye",
                if shown {
                    &glyphs::EYE
                } else {
                    &glyphs::EYE_OFF
                },
                if shown { "Hide" } else { "Show" },
                k.c.text_muted,
                shown || active,
                k,
            )
            .on_press(move |s: &mut App| s.toggle_shown(id)),
        );
    if kind.is_none() {
        line = line.child(
            row_button(
                "remove",
                &glyphs::CLOSE,
                "Remove",
                k.c.danger.icon,
                active,
                k,
            )
            .on_press(move |s: &mut App| s.remove(id)),
        );
    }
    line
}

/// A quiet 24 pt icon button inside a list row, shown while the row is hovered or active.
fn row_button(
    key: &str,
    glyph: &'static Icon,
    label: &'static str,
    color: Color,
    visible: bool,
    k: &Kit,
) -> El {
    let b = el()
        .key(key.to_string())
        .size(24.0, 24.0)
        .radius(6.0)
        .center()
        .hover(ink(k.dark).alpha(0.08))
        .role("button")
        .label(label)
        .help(label)
        .cursor(Cursor::Pointer)
        .child(icon(glyph, 14.0).color(color));
    if visible {
        b
    } else {
        b.group_opacity(0.0, 1.0)
    }
}

fn controls(s: &App, k: &Kit) -> El {
    let style_index = Style::ALL.iter().position(|st| *st == s.style);
    let labels = Style::ALL.map(Style::label);
    let pct = format!("{:.0}%", s.strength * 100.0);
    let mut block = col()
        .key("controls")
        .gap(12.0)
        .px(4.0)
        .child(
            SegmentedControl::new(&labels, style_index)
                .label("Style")
                .width(Some(SIDE_W - 36.0))
                .on_pick(|s: &mut App, i: usize, _tx: &mut Tx| s.set_style(Style::ALL[i]))
                .build(k)
                .key("style"),
        )
        .child(
            row()
                .key("strength-row")
                .h(32.0)
                .gap(10.0)
                .center_y()
                .child(
                    text("Strength")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(k.c.text_muted),
                )
                .child(
                    Slider::new("strength", s.strength)
                        .label("Strength")
                        .hide_label()
                        .value_text(pct.clone())
                        .width(128.0)
                        .disabled(s.style == Style::Black)
                        .on_change(|s: &mut App, v: f32, _done: bool| s.set_strength(v))
                        .build(k),
                )
                .child(
                    text(pct)
                        .font(meta())
                        .color(k.c.text_muted)
                        .align(rune::Align::End)
                        .grow(1.0)
                        .key("strength-value"),
                ),
        );
    if s.doc.is_some() {
        let flashing = |f: Flash| s.flash.is_some_and(|(on, _)| on == f);
        block = block.child(
            row()
                .key("actions")
                .gap(8.0)
                .child(
                    Button::new(if flashing(Flash::Saved) {
                        "Saved"
                    } else {
                        "Save"
                    })
                    .rolling("save-label")
                    .variant(ButtonVariant::Neutral)
                    .on_press_tx(|s: &mut App, tx: &mut Tx| s.save(tx))
                    .build(k)
                    .key("save")
                    .grow(1.0),
                )
                .child(
                    Button::new(if flashing(Flash::Copied) {
                        "Copied"
                    } else {
                        "Copy"
                    })
                    .rolling("copy-label")
                    .variant(ButtonVariant::Contrast)
                    .on_press(|s: &mut App| s.export(Target::Clipboard))
                    .build(k)
                    .key("copy")
                    .grow(1.0),
                ),
        );
    }
    block
}

fn drop_zone(s: &App, k: &Kit) -> El {
    let mod_key = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    };
    let ink = ink(k.dark);
    el().key("drop")
        .pin(Some(16.0), Some(16.0), Some(16.0), Some(16.0))
        .radius(12.0)
        .continuous_corners()
        .border(1.5, ink.alpha(if s.drop_hover { 0.35 } else { 0.14 }))
        .border_dash(6.0, 6.0)
        .fill(if s.drop_hover {
            ink.alpha(0.03)
        } else {
            Color::TRANSPARENT
        })
        .child(
            col()
                .w_full()
                .h_full()
                .center()
                .gap(10.0)
                .transition(Transition::opacity())
                .child(
                    text("Drop a screenshot here")
                        .font(TextStyle::new(15.0, 500.0))
                        .color(k.c.text_base)
                        .key("title"),
                )
                .child(
                    row()
                        .key("hint")
                        .gap(6.0)
                        .center_y()
                        .child(
                            text("or paste it with")
                                .font(TextStyle::new(13.0, 400.0))
                                .color(k.c.text_muted),
                        )
                        .child(Keybind::new(&[mod_key, "V"]).build(k)),
                )
                .child(el().h(8.0))
                .child(
                    Button::new("Open image…")
                        .variant(ButtonVariant::Neutral)
                        .on_press_tx(|s: &mut App, tx: &mut Tx| s.ask_open(tx))
                        .build(k)
                        .key("open"),
                ),
        )
}

fn canvas(s: &App, doc: &Doc, k: &Kit, (pw, ph): (f32, f32), scale: f32) -> El {
    let (iw, ih) = (doc.pic.w as f32, doc.pic.h as f32);
    let room = (
        (pw - 2.0 * PANEL_PAD).max(1.0),
        (ph - 2.0 * PANEL_PAD).max(1.0),
    );
    let fit = (room.0 / iw).min(room.1 / ih).min(1.0 / scale.max(1.0));
    let (dw, dh) = (iw * fit, ih * fit);
    let mut picture = el()
        .key(format!("picture-{}", doc.seq))
        .absolute(((pw - dw) / 2.0).round(), ((ph - dh) / 2.0).round())
        .size(dw, dh)
        .pixels(&doc.base)
        .radius(10.0)
        .continuous_corners()
        .border(1.0, Color::BLACK.alpha(0.06))
        .shadow(
            10.0,
            32.0,
            Color::BLACK.alpha(if k.dark { 0.4 } else { 0.14 }),
        )
        .cursor(Cursor::Crosshair)
        .label("Image")
        .on_drag(move |s: &mut App, d: &mut Drag, _tx: &mut Tx| s.draw(d, fit))
        .transition(Transition::opacity().combined(Transition::scale(0.985)));
    for r in &doc.regions {
        let id = r.mark.id;
        if s.hover == Some(id) || s.selected == Some(id) {
            picture = picture.child(ring(r.mark.rect, fit).key(format!("ring-{id}")));
        }
        picture = picture.child(region(r, fit, s.selected == Some(id)));
    }
    let tagged = s
        .hover
        .or(s.selected)
        .and_then(|id| doc.regions.iter().find(|r| r.mark.id == id));
    if let Some(r) = tagged {
        picture = picture.child(tag(r.mark, fit, dw, k.dark));
    }
    if let Gesture::Draw { from, to } = s.gesture {
        let r = Rect::spanning(from, to);
        picture = picture
            .child(
                ring(r, fit)
                    .key("draft-ring")
                    .transition(Transition::none()),
            )
            .child(
                el().key("draft")
                    .absolute(r.x * fit, r.y * fit)
                    .size(r.w * fit, r.h * fit)
                    .pixels(&s.draft)
                    .transition(Transition::none()),
            );
    }
    picture
}

/// The outline around the area being looked at, 3 pt out from it: a dark line with a white halo,
/// so it reads on light and dark pictures alike. It sits under the area, which keeps the pointer.
fn ring(rect: Rect, fit: f32) -> El {
    let line = rune::color::hex("#171717").expect("a valid colour");
    let halo = Color::WHITE.alpha(0.8);
    el().absolute(rect.x * fit - 3.0, rect.y * fit - 3.0)
        .size(rect.w * fit + 6.0, rect.h * fit + 6.0)
        .radius(4.0)
        .border(1.5, line)
        .box_shadow(Shadow {
            spread: 1.0,
            color: halo,
            ..Shadow::default()
        })
        .transition(Transition::opacity())
}

fn region(r: &Region, fit: f32, selected: bool) -> El {
    let Mark {
        id,
        rect,
        kind,
        shown,
    } = r.mark;
    let (w, h) = (rect.w * fit, rect.h * fit);
    let appear = if kind.is_some() {
        Transition::opacity().combined(Transition::scale(0.9))
    } else {
        Transition::none()
    };
    let mut e = el()
        .key(format!("mark-{id}"))
        .absolute(rect.x * fit, rect.y * fit)
        .size(w, h)
        .cursor(Cursor::Grab)
        .label(kind.map_or("Your area", Kind::label))
        .transition(appear)
        .on_hover_change(move |s: &mut App, inside: bool, _tx: &mut Tx| s.hover_mark(id, inside))
        .on_drag(move |s: &mut App, d: &mut Drag, _tx: &mut Tx| s.drag_mark(id, d, fit, false));
    if !shown {
        e = e.pixels(&r.patch);
    }
    if selected {
        e = e.child(
            el().key("resize")
                .absolute(w - 6.0, h - 6.0)
                .size(12.0, 12.0)
                .radius(6.0)
                .fill(Color::WHITE)
                .shadow(1.0, 4.0, Color::BLACK.alpha(0.45))
                .cursor(Cursor::ResizeNwse)
                .label("Resize")
                .on_drag(move |s: &mut App, d: &mut Drag, _tx: &mut Tx| {
                    s.drag_mark(id, d, fit, true)
                }),
        );
    }
    e
}

/// The name of the area being looked at, in a pill beside it (left of it near the right edge).
fn tag(mark: Mark, fit: f32, dw: f32, dark: bool) -> El {
    let label = mark.kind.map_or("Your area", Kind::label);
    let (fill, fg) = if dark {
        (
            Color::WHITE,
            rune::color::hex("#0A0A0A").expect("a valid colour"),
        )
    } else {
        (
            rune::color::hex("#171717").expect("a valid colour"),
            Color::WHITE,
        )
    };
    let r = mark.rect;
    let (x, y, w, h) = (r.x * fit, r.y * fit, r.w * fit, r.h * fit);
    let width = label.chars().count() as f32 * 6.6 + 18.0;
    let left = if x + w + 8.0 + width <= dw {
        x + w + 8.0
    } else {
        (x - 8.0 - width).max(0.0)
    };
    row()
        .key("tag")
        .absolute(left, y + h / 2.0 - 11.0)
        .h(22.0)
        .px(9.0)
        .radius(11.0)
        .fill(fill)
        .center_y()
        .transition(Transition::opacity())
        .child(text(label).font(TextStyle::new(12.0, 500.0)).color(fg))
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if s.flash.is_some_and(|(_, until)| now >= until) {
        s.flash = None;
        changed = true;
    }
    let done = s.worker.as_ref().map(Worker::take).unwrap_or_default();
    for d in done {
        s.apply(d, now, tx);
        changed = true;
    }
    changed
}

fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if OPEN.matches_tx(ev, tx) {
        s.ask_open(tx);
        return true;
    }
    if s.doc.is_none() {
        return false;
    }
    if COPY.matches_tx(ev, tx) {
        s.export(Target::Clipboard);
        return true;
    }
    if SAVE.matches_tx(ev, tx) {
        s.save(tx);
        return true;
    }
    if UNDO.matches_tx(ev, tx) {
        s.undo();
        return true;
    }
    match (&ev.key, s.selected) {
        (Key::Delete | Key::Backspace, Some(id)) => {
            s.remove(id);
            true
        }
        (Key::Escape, Some(_)) => {
            s.selected = None;
            true
        }
        _ => false,
    }
}

fn spec() -> AppSpec<App> {
    AppSpec::<App> {
        min_size: Some((720.0, 480.0)),
        scenes: &[
            ("empty", |_| {}),
            ("drop", |s| s.drop_hover = true),
            ("scanning", |s| s.load_sample(false)),
            ("found", |s| s.load_sample(true)),
            ("pixelate", |s| {
                s.load_sample(true);
                s.set_style(Style::Pixelate);
            }),
            ("black", |s| {
                s.load_sample(true);
                s.set_style(Style::Black);
            }),
            ("selected", |s| {
                s.load_sample(true);
                let id = s.push_region(Rect::new(64.0, 64.0, 330.0, 50.0), None);
                s.selected = Some(id);
            }),
            ("review", App::review),
            ("glass-empty", |s| s.assume_blur = true),
            ("glass-review", |s| {
                s.assume_blur = true;
                s.review();
            }),
            ("glass-found", |s| {
                s.assume_blur = true;
                s.load_sample(true);
            }),
            ("glass-menu", |s| {
                s.assume_blur = true;
                s.load_sample(true);
                s.menu_at = Some(PointerPress { x: 820.0, y: 120.0 });
            }),
        ],
        setup: Some(|s, waker| s.worker = Some(Worker::start(waker))),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Hush", (1080.0, 760.0), App::launch, view)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    if args.len() > 1 {
        unsafe {
            use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    if let Some(i) = args.iter().position(|a| a == "--scan") {
        let path = args.get(i + 1).expect("usage: hush --scan <image>");
        let pic =
            Picture::decode(&std::fs::read(path).expect("a readable file")).expect("an image");
        for f in ocr::Scanner::load()
            .and_then(|s| s.find(&pic))
            .expect("the scan runs")
        {
            println!("{:<13} {}", f.kind.label(), f.text);
        }
        return;
    }
    rune::prewarm_gpu();
    let backdrop = if cfg!(target_os = "windows") {
        WindowBackdrop::Acrylic
    } else {
        WindowBackdrop::Blur
    };
    rune::App::new(spec())
        .window_options(WindowOptions {
            transparent: true,
            ..WindowOptions::default()
        })
        .window_backdrop(backdrop)
        .run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Mods, Runtime};

    const SIZE: (f32, f32) = (1080.0, 760.0);

    fn runtime(scan: bool) -> Runtime<App> {
        let mut app = App::new();
        app.load_sample(scan);
        let mut rt = Runtime::new(app, view, SIZE, Env::new(true, 2.0));
        rt.on_key = Some(on_key);
        rt.frame(0.0);
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<App>) {
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn rect(rt: &Runtime<App>, key: &str) -> [f32; 4] {
        rt.presented(key)
            .unwrap_or_else(|| panic!("no element keyed {key:?}"))
            .0
    }

    fn drag(rt: &mut Runtime<App>, from: (f32, f32), to: (f32, f32)) {
        rt.pointer_move(from.0, from.1);
        rt.pointer_down(from.0, from.1);
        rt.frame(1.0 / 60.0);
        for step in 1..=6 {
            let t = step as f32 / 6.0;
            rt.pointer_move(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_up(to.0, to.1);
        settle(rt);
    }

    fn key(rt: &mut Runtime<App>, key: Key, cmd: bool) {
        rt.key(KeyEvent {
            key,
            mods: Mods {
                cmd,
                ctrl: cmd && !cfg!(target_os = "macos"),
                ..Mods::default()
            },
        });
        settle(rt);
    }

    fn marks(rt: &Runtime<App>) -> Vec<Mark> {
        rt.state.marks()
    }

    /// A blank stretch of the sample's picture, right of the short lines.
    fn blank(rt: &Runtime<App>) -> (f32, f32) {
        let [x, y, w, h] = rect(rt, "picture-1");
        (x + w * 0.7, y + h * 0.55)
    }

    #[test]
    fn dragging_on_the_picture_hides_a_new_area_and_selects_it() {
        let mut rt = runtime(false);
        let from = blank(&rt);
        drag(&mut rt, from, (from.0 + 80.0, from.1 + 30.0));
        let marks = marks(&rt);
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].kind, None);
        assert_eq!(rt.state.selected, Some(marks[0].id));
        let fit = rect(&rt, "picture-1")[2] / 1120.0;
        assert!(
            (marks[0].rect.w * fit - 80.0).abs() < 1.5,
            "width follows the drag: {:?}",
            marks[0].rect
        );
        assert!(
            rt.find(&format!("mark-{}", marks[0].id)).is_some(),
            "the area is drawn"
        );
    }

    #[test]
    fn a_click_without_dragging_adds_nothing() {
        let mut rt = runtime(false);
        let at = blank(&rt);
        drag(&mut rt, at, at);
        assert!(marks(&rt).is_empty());
    }

    #[test]
    fn dragging_an_area_moves_it() {
        let mut rt = runtime(false);
        let from = blank(&rt);
        drag(&mut rt, from, (from.0 + 80.0, from.1 + 30.0));
        let before = marks(&rt)[0].rect;
        let id = marks(&rt)[0].id;
        let [x, y, w, h] = rect(&rt, &format!("mark-{id}"));
        let centre = (x + w / 3.0, y + h / 2.0);
        drag(&mut rt, centre, (centre.0 - 40.0, centre.1 + 20.0));
        let after = marks(&rt)[0].rect;
        let fit = rect(&rt, "picture-1")[2] / 1120.0;
        assert!(
            ((after.x - before.x) * fit + 40.0).abs() < 1.5,
            "{before:?} -> {after:?}"
        );
        assert!(
            ((after.y - before.y) * fit - 20.0).abs() < 1.5,
            "{before:?} -> {after:?}"
        );
        assert_eq!((after.w, after.h), (before.w, before.h));
    }

    #[test]
    fn the_corner_handle_resizes_the_selected_area() {
        let mut rt = runtime(false);
        let from = blank(&rt);
        drag(&mut rt, from, (from.0 + 80.0, from.1 + 30.0));
        let before = marks(&rt)[0].rect;
        let id = marks(&rt)[0].id;
        let handle = rt
            .find(&format!("mark-{id}/resize"))
            .expect("the selected area has a handle");
        drag(&mut rt, handle, (handle.0 + 30.0, handle.1 + 10.0));
        let after = marks(&rt)[0].rect;
        assert!(
            after.w > before.w && after.h > before.h,
            "{before:?} -> {after:?}"
        );
        assert_eq!((after.x, after.y), (before.x, before.y));
    }

    #[test]
    fn delete_removes_the_selected_area_and_undo_brings_it_back() {
        let mut rt = runtime(false);
        let from = blank(&rt);
        drag(&mut rt, from, (from.0 + 80.0, from.1 + 30.0));
        let drawn = marks(&rt);
        key(&mut rt, Key::Delete, false);
        assert!(marks(&rt).is_empty());
        key(&mut rt, Key::Command('z'), true);
        assert_eq!(marks(&rt), drawn);
        key(&mut rt, Key::Command('z'), true);
        assert!(marks(&rt).is_empty(), "undo again removes the drawn area");
    }

    fn click(rt: &mut Runtime<App>, key: &str) {
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("no element keyed {key:?}"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    #[test]
    fn a_drawn_areas_row_removes_it() {
        let mut rt = runtime(false);
        let from = blank(&rt);
        drag(&mut rt, from, (from.0 + 80.0, from.1 + 30.0));
        let id = marks(&rt)[0].id;
        click(&mut rt, &format!("row-{id}/remove"));
        assert!(marks(&rt).is_empty());
    }

    #[test]
    fn the_eye_leaves_a_finding_visible_and_out_of_the_export() {
        let mut rt = runtime(true);
        let id = marks(&rt)[0].id;
        click(&mut rt, &format!("row-{id}/eye"));
        assert!(marks(&rt)[0].shown);
        assert_eq!(rt.state.hidden_rects().len(), 7);
        let count = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("count"))
            .and_then(|e| e.text);
        assert_eq!(count.as_deref(), Some("7 of 8"));
        key(&mut rt, Key::Command('z'), true);
        assert!(!marks(&rt)[0].shown, "undo hides it again");
    }

    #[test]
    fn hovering_a_row_points_at_its_area_on_the_picture() {
        let mut rt = runtime(true);
        let id = marks(&rt)[2].id;
        let (x, y) = rt.find(&format!("row-{id}")).expect("a row per finding");
        rt.pointer_move(x, y);
        settle(&mut rt);
        assert_eq!(rt.state.hover, Some(id));
        let [tx, ty, _, th] = rect(&rt, "tag");
        let [mx, my, mw, mh] = rect(&rt, &format!("mark-{id}"));
        assert!(tx > mx + mw, "the label sits right of the area");
        assert!(
            (ty + th / 2.0 - (my + mh / 2.0)).abs() < 1.0,
            "centred on it"
        );
    }

    #[test]
    fn picking_black_repaints_every_area_solid_black() {
        let mut rt = runtime(false);
        let from = blank(&rt);
        drag(&mut rt, from, (from.0 + 80.0, from.1 + 30.0));
        let [x, y, w, h] = rect(&rt, "style");
        let (bx, by) = (x + w * 5.0 / 6.0, y + h / 2.0);
        rt.pointer_move(bx, by);
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        settle(&mut rt);
        assert_eq!(rt.state.style, Style::Black);
        let doc = rt.state.doc.as_ref().expect("a picture");
        let (_, _, rgba) = doc.regions[0].patch.to_rgba().expect("a painted patch");
        assert!(rgba.chunks(4).all(|px| px == [0, 0, 0, 255]));
    }

    #[test]
    fn the_scan_hides_every_planted_detail() {
        let rt = runtime(true);
        let mut kinds: Vec<&str> = marks(&rt)
            .iter()
            .filter_map(|m| m.kind.map(Kind::label))
            .collect();
        kinds.sort();
        assert_eq!(
            kinds,
            [
                "CPR number",
                "Card number",
                "Email",
                "Email",
                "IBAN",
                "IP address",
                "Key or token",
                "Phone"
            ]
        );
    }

    #[test]
    fn pasting_an_image_onto_the_empty_window_opens_it() {
        let mut rt = Runtime::new(App::new(), view, SIZE, Env::new(true, 2.0));
        rt.frame(0.0);
        let image = ClipboardImage::from_png(SAMPLE).expect("the sample is a PNG");
        rt.paste_content(ClipboardContent::default().with_image(image));
        settle(&mut rt);
        assert_eq!(rt.state.seq, 1, "the pasted picture is sent off to open");
    }

    #[test]
    fn the_window_menu_turns_translucency_off() {
        let mut rt = runtime(false);
        let page_alpha = |rt: &Runtime<App>| {
            let window = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("window"));
            window.expect("the window").fill.a
        };
        rt.set_window_backdrop(WindowBackdrop::Blur);
        settle(&mut rt);
        assert_eq!(
            page_alpha(&rt),
            FROST_UNTINTED,
            "the page frosts the compositor blur"
        );
        rt.secondary_down(40.0, 40.0);
        rt.secondary_up(40.0, 40.0);
        settle(&mut rt);
        let (x, y) = rt.find("translucent").expect("the menu shows the setting");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert!(!rt.state.translucent);
        assert!(rt.state.menu_at.is_none(), "choosing closes the menu");
        assert_eq!(page_alpha(&rt), 1.0, "the page is solid again");
    }

    #[test]
    fn controls_reach_assistive_technology() {
        let rt = runtime(false);
        let tree = rt.accessibility_json().to_string();
        for name in ["Close image", "Style", "Strength", "Save", "Copy", "Image"] {
            assert!(tree.contains(name), "{name} is named");
        }
    }
}
