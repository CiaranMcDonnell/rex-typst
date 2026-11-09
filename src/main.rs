//! rex-typst: a live Typst preview drawn in a Rex pane with kitty graphics.

mod editor;
mod kitty;
mod project;
mod remote;
mod search;
mod world;

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use base64::Engine;
use clap::Parser;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use crossterm::{cursor, execute, terminal};
use notify::{RecursiveMode, Watcher};
use typst::World;
use typst::WorldExt;
use typst::diag::{Severity, SourceDiagnostic, Warned};
use typst::introspection::PagedPosition;
use typst::layout::{Abs, Frame, FrameItem, Point, Size, Transform};
use typst::syntax::FileId;
use typst::utils::{Scalar, hash128};
use typst_ide::Jump;
use typst_layout::PagedDocument;

use editor::{Editor, EditorLink, FromEditor};
use search::Search;
use world::TypstWorld;

#[derive(Parser)]
#[command(version, about = "Live Typst preview in a Rex pane, drawn with kitty graphics")]
struct Args {
    /// The file to preview. Default: the document that includes the .typ
    /// file open in the editor pane, else that file, else main.typ or the
    /// only .typ file in the current directory.
    file: Option<PathBuf>,
    /// The project root. Default: $TYPST_ROOT, else the nearest directory
    /// with typst.toml or .git, else the file's directory.
    #[arg(long)]
    root: Option<PathBuf>,
    /// The Rex block the editor runs in, to follow it and jump it to clicks.
    #[arg(long)]
    editor_block: Option<String>,
    /// Neovim's RPC socket, if it can't be found from the editor block.
    #[arg(long)]
    nvim: Option<String>,
    /// Start fitting the whole page instead of the width.
    #[arg(long)]
    fit_page: bool,
    /// Start with inverted colors, for a dark preview.
    #[arg(long)]
    invert: bool,
    /// Invert images too, when inverting. By default they keep their colors.
    #[arg(long)]
    invert_images: bool,
    /// Don't scroll the preview to the editor's cursor.
    #[arg(long)]
    no_follow: bool,
    /// Leave the focus on the preview after a click jumps the editor.
    #[arg(long)]
    no_focus_editor: bool,
    /// Don't move the editor's cursor to the search match gone to.
    #[arg(long)]
    no_search_jump: bool,
    /// Keep the editor's cursor in the middle of the preview.
    #[arg(long)]
    center: bool,
    /// Megabytes of rendered pages to keep in the terminal. Pages further
    /// from the view are freed past this, and rendered again when they come
    /// back. Pages on screen are always kept.
    #[arg(long, default_value_t = 40, value_name = "MB")]
    image_mb: usize,
    /// Send a JSON request to the running preview with process ID PID, print
    /// its reply, and exit. The Lua module's palette search uses it.
    #[arg(long, num_args = 2, value_names = ["PID", "REQUEST"])]
    remote: Option<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Fit {
    Width,
    Page,
}

#[derive(Clone, Copy)]
struct Term {
    cols: u16,
    rows: u16,
    cw: u32,
    ch: u32,
}

impl Term {
    fn query() -> Self {
        let (cols, rows) = terminal::size().unwrap_or((80, 24));
        let (mut cw, mut ch) = (0, 0);
        if let Ok(ws) = terminal::window_size() {
            if ws.width > 0 && ws.columns > 0 {
                cw = ws.width as u32 / ws.columns as u32;
                ch = ws.height as u32 / ws.rows.max(1) as u32;
            }
        }
        if cw == 0 || ch == 0 {
            (cw, ch) = rex_cell_size().unwrap_or((8, 16));
        }
        Self { cols: cols.max(1), rows: rows.max(2), cw, ch }
    }
}

/// Cell size from Rex, for terminals that don't report pixels in the ioctl.
fn rex_cell_size() -> Option<(u32, u32)> {
    let block = std::env::var("REX_BLOCK").ok()?;
    let out = std::process::Command::new("rex").args(["block", "call", "-b", &block, "size", "{}"]).output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some((v.get("cell_width_px")?.as_u64()? as u32, v.get("cell_height_px")?.as_u64()? as u32))
}

/// Where a page sits in the scrolling column of pages.
struct Slot {
    /// First row of the page, counting rows from the top of the document.
    top: usize,
    /// Size on screen in cells.
    cols: u16,
    rows: u16,
    /// Column of its left edge, counting from the left of the widest page.
    col: u16,
    /// Pixels per point.
    scale: f64,
    /// Identifies the rendered image: the page's content, scale and colors.
    key: u128,
}

/// A compile error or warning, and where it is.
struct Problem {
    text: String,
    at: Option<Place>,
}

/// A place in a source file: the file, 1-based line, and 1-based byte
/// column, which is how the editor link counts.
type Place = (PathBuf, usize, usize);

/// The place of a byte offset in a source file.
fn place(world: &TypstWorld, id: FileId, offset: usize) -> Option<Place> {
    let path = world.path(id)?;
    let source = world.source(id).ok()?;
    let lines = source.lines();
    let line = lines.byte_to_line(offset)?;
    let col = offset - lines.line_to_byte(line)?;
    Some((path, line + 1, col + 1))
}

/// The place in the source of the start of a search match. None for text
/// that no source stands behind, such as page numbers, and for text in a
/// link, where a click follows the link instead.
fn match_place(world: &TypstWorld, doc: &PagedDocument, m: &search::Match) -> Option<Place> {
    let &[l, t, r, b] = m.rects.first()?;
    let page = NonZeroUsize::new(m.page + 1)?;
    // Just inside the left edge, and well inside the left half of even a
    // narrow first glyph: the right half would give the character after it.
    let point = Point::new(Abs::pt(l + (r - l).min(0.5) / 2.0), Abs::pt((t + b) / 2.0));
    match typst_ide::jump_from_click(world, doc, &PagedPosition { page, point })? {
        Jump::File(id, offset) => place(world, id, offset),
        _ => None,
    }
}

/// A rendered page in the terminal's image store.
struct Image {
    id: u32,
    /// Raw size, which is what the terminal keeps.
    bytes: usize,
}

/// The search query being typed after `/`, and what to go back to if it's
/// cancelled.
struct Input {
    text: String,
    prev_query: String,
    prev_current: Option<usize>,
    scroll: usize,
    hscroll: usize,
}

/// Where the time went in a draw that rendered pages, for `t`.
#[derive(Clone, Copy, Default)]
struct DrawTimes {
    pages: usize,
    /// Typst's rasterizer.
    render: Duration,
    /// Padding to cells, the colors, and the dark preview's inversion.
    convert: Duration,
    /// Compressing and encoding for the kitty protocol.
    encode: Duration,
    /// Writing the frame to the terminal, and how much.
    write: Duration,
    bytes: usize,
}

/// Gap between pages, in rows.
const GAP: usize = 1;

/// Zoom limits, relative to the fit. The widest page is also kept under
/// MAX_PAGE_PX wide, so a zoomed page stays a sensible image to upload.
const MIN_ZOOM: f64 = 0.25;
const MAX_ZOOM: f64 = 4.0;
const ZOOM_STEP: f64 = 1.25;
const MAX_PAGE_PX: f64 = 6000.0;

struct App {
    world: TypstWorld,
    main: PathBuf,
    doc: Option<PagedDocument>,
    page_hashes: Vec<u128>,
    errors: Vec<Problem>,
    warnings: Vec<Problem>,
    /// The error or warning `e` goes to next.
    next_problem: usize,
    compile_ms: u128,
    term: Term,
    scroll: usize,
    /// Columns scrolled right, when zoomed pages are wider than the pane.
    hscroll: usize,
    fit: Fit,
    /// Scale relative to the fit.
    zoom: f64,
    invert: bool,
    /// Invert images along with the rest, when inverting.
    invert_images: bool,
    follow: bool,
    /// Move the editor's cursor to the search match gone to.
    search_jump: bool,
    /// Keep the editor's cursor in the middle of the view.
    center: bool,
    slots: Vec<Slot>,
    total_rows: usize,
    /// Width of the widest page, in cells.
    content_cols: usize,
    /// Rendered pages in the terminal's image store, by slot key.
    images: HashMap<u128, Image>,
    /// Bytes of images to keep in the store, past the ones on screen.
    image_budget: usize,
    next_id: u32,
    placed: HashSet<u32>,
    /// Images no page uses any more. They stay on screen until the next draw
    /// has placed their replacements, so a changed page never blinks out.
    stale: Vec<u32>,
    message: Option<(String, Instant)>,
    editor: EditorLink,
    watcher: notify::RecommendedWatcher,
    watched: HashSet<PathBuf>,
    deps: HashSet<PathBuf>,
    /// Paths that have an unsaved buffer in the compiler.
    overlaid: HashSet<PathBuf>,
    /// "Compiling…" is on screen.
    placeholder: bool,
    /// Rows above the status line that hold error text.
    error_rows: usize,
    search: Search,
    /// Typing a search query.
    input: Option<Input>,
    /// What to put back if the palette search is cancelled.
    remote_saved: Option<Input>,
    dirty: bool,
    /// Show where the time goes in the status line.
    show_times: bool,
    /// The draw in progress, and the last one that rendered pages.
    draw_times: DrawTimes,
    last_times: Option<DrawTimes>,
}

impl App {
    fn view_rows(&self) -> usize {
        let errs = self.errors.len().min(3);
        (self.term.rows as usize).saturating_sub(1 + errs).max(1)
    }

    fn notify(&mut self, msg: impl Into<String>) {
        self.message = Some((msg.into(), Instant::now()));
        self.dirty = true;
    }

    fn compile(&mut self) {
        program_status("working", &format!("Compiling {}", file_name(&self.main)));
        let start = Instant::now();
        let Warned { output, warnings } = typst::compile::<PagedDocument>(&self.world);
        self.compile_ms = start.elapsed().as_millis();
        let old: Vec<String> = self.errors.iter().chain(&self.warnings).map(|p| p.text.clone()).collect();
        self.warnings = warnings.iter().map(|d| self.describe(d)).collect();
        match output {
            Ok(doc) => {
                self.page_hashes = doc.pages().iter().map(hash128).collect();
                self.doc = Some(doc);
                self.errors.clear();
                let n = self.page_hashes.len();
                program_status("idle", &format!("{} · {n} page{}", file_name(&self.main), if n == 1 { "" } else { "s" }));
            }
            Err(errs) => {
                self.errors = errs.iter().filter(|d| d.severity == Severity::Error).map(|d| self.describe(d)).collect();
                program_status("error", &format!("Compile error in {}", file_name(&self.main)));
            }
        }
        // Start over at the first one when they change.
        if !self.errors.iter().chain(&self.warnings).map(|p| &p.text).eq(old.iter()) {
            self.next_problem = 0;
        }
        // Find the search again in the new pages, without moving the view.
        if self.search.active() {
            let query = self.search.query.clone();
            self.search.run(self.doc.as_ref(), &self.page_hashes, &query);
        }
        // Drop memoized results unused for the last 10 compiles, like `typst watch`.
        typst::comemo::evict(10);
        self.update_watches();
        self.relayout();
        self.dirty = true;
    }

    fn describe(&self, d: &SourceDiagnostic) -> Problem {
        let at = d.span.id().and_then(|id| place(&self.world, id, self.world.range(d.span)?.start));
        let prefix = at.as_ref().map(|(path, line, _)| {
            let shown = path.strip_prefix(self.world.root()).unwrap_or(path).display().to_string();
            format!("{shown}:{line}: ")
        });
        Problem { text: format!("{}{}", prefix.unwrap_or_default(), d.message), at }
    }

    /// Jump the editor to the next error, or warning when there are no
    /// errors, going round.
    fn goto_problem(&mut self) {
        let list = if self.errors.is_empty() { &self.warnings } else { &self.errors };
        let located: Vec<(&(PathBuf, usize, usize), &str)> =
            list.iter().filter_map(|p| Some((p.at.as_ref()?, p.text.as_str()))).collect();
        if located.is_empty() {
            let msg = if list.is_empty() { "no errors or warnings" } else { "the errors aren't in a file" };
            self.notify(msg);
            return;
        }
        let i = self.next_problem % located.len();
        let ((path, line, col), text) = (located[i].0.clone(), located[i].1.to_string());
        let n = located.len();
        self.next_problem = i + 1;
        self.editor.goto(path, line, col);
        self.notify(format!("{}/{n} {text}", i + 1));
    }

    /// Watch the directories of the files the last compile read.
    fn update_watches(&mut self) {
        let deps: HashSet<PathBuf> = self.world.dependencies().into_iter().chain([self.main.clone()]).collect();
        let dirs: HashSet<PathBuf> = deps.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
        for d in dirs.difference(&self.watched) {
            let _ = self.watcher.watch(d, RecursiveMode::NonRecursive);
        }
        for d in self.watched.difference(&dirs) {
            let _ = self.watcher.unwatch(d);
        }
        self.watched = dirs;
        self.deps = deps;
    }

    /// Pixels per point that fit the pages in the pane, and the most the
    /// zoom can be.
    fn fit_scale(&self) -> Option<(f64, f64)> {
        let doc = self.doc.as_ref()?;
        let t = self.term;
        let avail_w = (t.cols.saturating_sub(2) as u32 * t.cw).max(t.cw) as f64;
        let avail_h = (self.view_rows().saturating_sub(1) as u32 * t.ch).max(t.ch) as f64;
        let max_w = doc.pages().iter().map(|p| p.frame.width().to_pt()).fold(1.0, f64::max);
        let max_h = doc.pages().iter().map(|p| p.frame.height().to_pt()).fold(1.0, f64::max);
        let fit = match self.fit {
            Fit::Width => avail_w / max_w,
            Fit::Page => (avail_w / max_w).min(avail_h / max_h),
        }
        .max(0.05);
        let max_zoom = MAX_ZOOM.min(MAX_PAGE_PX / (fit * max_w)).max(1.0);
        Some((fit, max_zoom))
    }

    fn relayout(&mut self) {
        self.slots.clear();
        self.total_rows = 0;
        self.content_cols = 0;
        let Some((fit, max_zoom)) = self.fit_scale() else { return };
        self.zoom = self.zoom.clamp(MIN_ZOOM, max_zoom);
        let scale = fit * self.zoom;
        let Some(doc) = &self.doc else { return };
        let t = self.term;
        let mut top = 0;
        for (i, page) in doc.pages().iter().enumerate() {
            let w = (page.frame.width().to_pt() * scale).ceil() as u32;
            let h = (page.frame.height().to_pt() * scale).ceil() as u32;
            let cols = w.div_ceil(t.cw).clamp(1, u16::MAX as u32) as u16;
            let rows = h.div_ceil(t.ch).clamp(1, u16::MAX as u32) as u16;
            let marks = self.search.page_key(i);
            let key = hash128(&(self.page_hashes[i], scale.to_bits(), self.invert, self.invert_images, t.cw, t.ch, marks));
            self.slots.push(Slot { top, cols, rows, col: 0, scale, key });
            top += rows as usize + GAP;
        }
        self.total_rows = top.saturating_sub(GAP);
        // Center each page in the column of pages.
        self.content_cols = self.slots.iter().map(|s| s.cols as usize).max().unwrap_or(0);
        for s in &mut self.slots {
            s.col = ((self.content_cols - s.cols as usize) / 2) as u16;
        }
        // Images no page uses any more: draw frees them once their
        // replacements are on screen.
        let keys: HashSet<u128> = self.slots.iter().map(|s| s.key).collect();
        let stale = &mut self.stale;
        self.images.retain(|k, img| {
            let keep = keys.contains(k);
            if !keep {
                stale.push(img.id);
            }
            keep
        });
        self.placed.retain(|id| self.images.values().any(|v| v.id == *id));
        self.clamp_scroll();
    }

    fn max_scroll(&self) -> usize {
        self.total_rows.saturating_sub(self.view_rows())
    }

    fn max_hscroll(&self) -> usize {
        self.content_cols.saturating_sub(self.term.cols as usize)
    }

    /// Screen column of the left edge of the column of pages: centered when
    /// the pages fit, else scrolled.
    fn x_origin(&self) -> isize {
        let cols = self.term.cols as usize;
        if self.content_cols <= cols { ((cols - self.content_cols) / 2) as isize } else { -(self.hscroll as isize) }
    }

    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.min(self.max_scroll());
        self.hscroll = self.hscroll.min(self.max_hscroll());
    }

    fn hscroll_by(&mut self, delta: isize) {
        self.hscroll = self.hscroll.saturating_add_signed(delta);
        self.clamp_scroll();
        self.dirty = true;
    }

    /// Zoom, keeping the middle of the view where it is.
    fn set_zoom(&mut self, zoom: f64) {
        let Some((_, max_zoom)) = self.fit_scale() else { return };
        let zoom = zoom.clamp(MIN_ZOOM, max_zoom);
        if (zoom - self.zoom).abs() < 1e-6 {
            self.notify(format!("zoom {}%", (self.zoom * 100.0).round()));
            return;
        }
        let view = self.view_rows();
        let cols = self.term.cols as usize;
        let mid = self.scroll + view / 2;
        let anchor = self.slots.iter().rposition(|s| s.top <= mid).map(|i| {
            let s = &self.slots[i];
            (i, ((mid - s.top) as f64 / s.rows as f64).min(1.0))
        });
        let fx = if self.content_cols > cols {
            (self.hscroll + cols / 2) as f64 / self.content_cols as f64
        } else {
            0.5
        };
        self.zoom = zoom;
        self.relayout();
        if let Some((s, fy)) = anchor.and_then(|(i, fy)| Some((self.slots.get(i)?, fy))) {
            self.scroll = (s.top as f64 + fy * s.rows as f64 - (view / 2) as f64).max(0.0) as usize;
        }
        self.hscroll = (fx * self.content_cols as f64 - (cols / 2) as f64).max(0.0) as usize;
        self.clamp_scroll();
        self.notify(format!("zoom {}%", (self.zoom * 100.0).round()));
    }

    fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta);
        self.clamp_scroll();
        self.dirty = true;
    }

    /// The page in view, 0-based: the last one starting above a third of the
    /// way down the view.
    fn current_page(&self) -> usize {
        let probe = self.scroll + self.view_rows() / 3;
        self.slots.iter().rposition(|s| s.top <= probe).unwrap_or(0)
    }

    /// The document row a match starts on.
    fn match_row(&self, i: usize) -> Option<usize> {
        let m = self.search.matches.get(i)?;
        let slot = self.slots.get(m.page)?;
        Some(slot.top + (m.rects.first()?[1] * slot.scale / self.term.ch as f64) as usize)
    }

    /// Scroll to a match and make it the current one.
    fn goto_match(&mut self, i: usize) {
        let Some(m) = self.search.matches.get(i) else { return };
        let Some(page) = NonZeroUsize::new(m.page + 1) else { return };
        let r = m.rects[0];
        let pos = PagedPosition { page, point: Point::new(Abs::pt(r[0]), Abs::pt(r[1])) };
        self.search.current = Some(i);
        self.relayout();
        self.reveal(&pos, false);
        self.dirty = true;
    }

    /// Move the editor's cursor to the source of a match the user went to,
    /// leaving the focus where it is so `n` and `N` keep working. Not for
    /// matches only shown along the way, while a query is typed or the
    /// palette's list is open: the cursor would wander off with every key.
    /// A match with no place in the source leaves the cursor where it is.
    fn follow_match(&self, i: usize) {
        if !self.search_jump {
            return;
        }
        let (Some(doc), Some(m)) = (&self.doc, self.search.matches.get(i)) else { return };
        if let Some((path, line, col)) = match_place(&self.world, doc, m) {
            self.editor.show(path, line, col);
        }
    }

    /// The first match at or below a row, going round to the first.
    fn match_from(&self, row: usize) -> Option<usize> {
        let n = self.search.matches.len();
        (0..n).find(|&i| self.match_row(i).is_some_and(|r| r >= row)).or((n > 0).then_some(0))
    }

    /// Start typing a search after `/`.
    fn begin_search(&mut self) {
        self.input = Some(Input {
            text: String::new(),
            prev_query: self.search.query.clone(),
            prev_current: self.search.current,
            scroll: self.scroll,
            hscroll: self.hscroll,
        });
        self.dirty = true;
    }

    /// Search as the query is typed, from where the view was when `/` was
    /// pressed.
    fn search_typed(&mut self) {
        let Some(input) = &self.input else { return };
        let (text, scroll, hscroll) = (input.text.clone(), input.scroll, input.hscroll);
        self.search.current = None;
        self.search.run(self.doc.as_ref(), &self.page_hashes, &text);
        self.scroll = scroll;
        self.hscroll = hscroll;
        match self.match_from(scroll) {
            Some(i) => self.goto_match(i),
            None => {
                self.relayout();
                self.dirty = true;
            }
        }
    }

    /// Put back the search and view from before `/`.
    fn cancel_search(&mut self) {
        let Some(input) = self.input.take() else { return };
        self.search.current = None;
        self.search.run(self.doc.as_ref(), &self.page_hashes, &input.prev_query);
        self.search.current = input.prev_current.filter(|&c| c < self.search.matches.len());
        self.scroll = input.scroll;
        self.hscroll = input.hscroll;
        self.relayout();
        self.dirty = true;
    }

    fn finish_search(&mut self) {
        // Enter on its own searches for the last query again, as in Vim.
        if let Some(input) = self.input.as_mut().filter(|i| i.text.is_empty() && !i.prev_query.is_empty()) {
            input.text = input.prev_query.clone();
            self.search_typed();
        }
        if self.search.active() && self.search.matches.is_empty() {
            // Keep the search there was, so a typo doesn't lose it.
            let q = self.search.query.clone();
            self.cancel_search();
            self.notify(format!("no matches for {q}"));
            return;
        }
        self.input = None;
        if !self.search.active() {
            self.relayout();
        } else if let Some(i) = self.search.current {
            self.follow_match(i);
        }
        self.dirty = true;
    }

    /// Go to the next match, or the previous with `back`, going round.
    fn step_match(&mut self, back: bool) {
        let n = self.search.matches.len();
        if n == 0 {
            return;
        }
        let i = match self.search.current {
            Some(c) if back => (c + n - 1) % n,
            Some(c) => (c + 1) % n,
            None => self.match_from(self.scroll).unwrap_or(0),
        };
        let wrapped = self.search.current.is_some_and(|c| if back { i > c } else { i < c });
        self.goto_match(i);
        self.follow_match(i);
        if wrapped {
            self.notify(if back { "search hit the top, went on from the bottom" } else { "search hit the bottom, went on from the top" });
        }
    }

    /// A key while typing a search.
    fn search_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let Some(input) = &mut self.input else { return };
        match k.code {
            KeyCode::Esc => self.cancel_search(),
            KeyCode::Char('c') | KeyCode::Char('g') if ctrl => self.cancel_search(),
            KeyCode::Enter => self.finish_search(),
            KeyCode::Backspace if input.text.is_empty() => self.cancel_search(),
            KeyCode::Backspace => {
                input.text.pop();
                self.search_typed();
            }
            KeyCode::Char('u') if ctrl => {
                input.text.clear();
                self.search_typed();
            }
            KeyCode::Char('w') if ctrl => {
                let t = input.text.trim_end().len();
                let cut = input.text[..t].rfind(char::is_whitespace).map_or(0, |p| p + 1);
                input.text.truncate(cut);
                self.search_typed();
            }
            KeyCode::Char(c) if !ctrl => {
                input.text.push(c);
                self.search_typed();
            }
            _ => {}
        }
    }

    /// Answer a request from the socket. See remote.rs.
    ///
    /// - `{"op": "state"}`: the search query, to start the palette with.
    /// - `{"op": "search", "query": Q}`: search and show the first match from
    ///   the view, keeping what was there for `cancel`. The reply lists the
    ///   matches, up to `limit`, with their page and the text around them.
    /// - `{"op": "goto", "index": I}`: show match I and keep the search.
    /// - `{"op": "step", "back": B}`: go to the next match, or the previous
    ///   with `back`, as `n` and `N` do. With no search on, it does nothing
    ///   and says so with a total of 0, where the keys would turn the page.
    /// - `{"op": "cancel"}`: put back the search and view from before.
    fn remote(&mut self, body: &serde_json::Value) -> serde_json::Value {
        use serde_json::json;
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("");
        match op {
            "state" => json!({ "query": self.search.query, "matches": self.search.matches.len() }),
            "search" => {
                let Some(query) = body.get("query").and_then(|v| v.as_str()) else {
                    return json!({ "error": "search needs a query" });
                };
                let limit = body.get("limit").and_then(|v| v.as_u64()).unwrap_or(2000) as usize;
                // A search typed in the pane gives way to this one.
                if let Some(input) = self.input.take() {
                    self.search.current = input.prev_current;
                    self.search.query = input.prev_query;
                }
                if self.remote_saved.is_none() {
                    self.remote_saved = Some(Input {
                        text: String::new(),
                        prev_query: self.search.query.clone(),
                        prev_current: self.search.current,
                        scroll: self.scroll,
                        hscroll: self.hscroll,
                    });
                }
                self.input = self.remote_saved.as_ref().map(|s| Input {
                    text: query.to_string(),
                    prev_query: s.prev_query.clone(),
                    prev_current: s.prev_current,
                    scroll: s.scroll,
                    hscroll: s.hscroll,
                });
                self.search_typed();
                self.input = None;
                if self.search.matches.is_empty() {
                    self.restore_remote();
                    self.notify(format!("no matches for {query}"));
                    return json!({ "query": query, "total": 0, "current": null, "matches": [] });
                }
                let matches: Vec<_> = self
                    .search
                    .matches
                    .iter()
                    .take(limit)
                    .map(|m| json!({ "page": m.page + 1, "text": self.search.snippet(m) }))
                    .collect();
                json!({
                    "query": query,
                    "total": self.search.matches.len(),
                    "current": self.search.current,
                    "matches": matches,
                })
            }
            "goto" => {
                let i = body.get("index").and_then(|v| v.as_u64()).map(|i| i as usize);
                self.remote_saved = None;
                match i.filter(|&i| i < self.search.matches.len()) {
                    Some(i) => {
                        self.goto_match(i);
                        self.follow_match(i);
                        json!({ "ok": true })
                    }
                    None => json!({ "error": "no such match" }),
                }
            }
            "step" => {
                // Not under a search that's still being typed or picked from.
                if self.input.is_some() || self.remote_saved.is_some() || self.search.matches.is_empty() {
                    return json!({ "total": 0, "current": null });
                }
                self.step_match(body.get("back").and_then(|v| v.as_bool()).unwrap_or(false));
                json!({ "total": self.search.matches.len(), "current": self.search.current })
            }
            "cancel" => {
                self.restore_remote();
                json!({ "ok": true })
            }
            _ => json!({ "error": format!("unknown op {op:?}") }),
        }
    }

    fn restore_remote(&mut self) {
        if let Some(saved) = self.remote_saved.take() {
            self.input = Some(saved);
            self.cancel_search();
        }
    }

    fn goto_page(&mut self, page: usize) {
        if let Some(s) = self.slots.get(page) {
            self.scroll = s.top;
            self.clamp_scroll();
            self.dirty = true;
        }
    }

    /// Scroll so a position in the document is in view, if it isn't, or
    /// always with `force`. In center mode it goes to the middle of the view.
    fn reveal(&mut self, pos: &PagedPosition, force: bool) {
        let Some(slot) = self.slots.get(pos.page.get() - 1) else { return };
        let row = slot.top + (pos.point.y.to_pt() * slot.scale / self.term.ch as f64) as usize;
        let col = slot.col as usize + (pos.point.x.to_pt() * slot.scale / self.term.cw as f64) as usize;
        let force = force || self.center;
        let view = self.view_rows();
        if force || row < self.scroll || row >= self.scroll + view {
            let anchor = if self.center { view / 2 } else { view / 3 };
            self.scroll = row.saturating_sub(anchor);
            self.dirty = true;
        }
        let cols = self.term.cols as usize;
        if self.content_cols > cols && (force || col < self.hscroll || col >= self.hscroll + cols) {
            self.hscroll = col.saturating_sub(cols / 2);
            self.dirty = true;
        }
        self.clamp_scroll();
    }

    /// Render a page into the terminal's image store, if it isn't there.
    fn ensure_image(&mut self, out: &mut Vec<u8>, i: usize) -> Option<u32> {
        let slot = &self.slots[i];
        if let Some(img) = self.images.get(&slot.key) {
            return Some(img.id);
        }
        let page = self.doc.as_ref()?.pages().get(i)?;
        let opts = typst_render::RenderOptions { pixel_per_pt: Scalar::new(slot.scale), render_bleed: false };
        let t0 = Instant::now();
        let pixmap = typst_render::render(page, &opts);
        let t1 = Instant::now();
        // Pad to whole cells, so page rows line up with terminal rows.
        let (pw, ph) = (pixmap.width(), pixmap.height());
        let w = slot.cols as u32 * self.term.cw;
        let h = slot.rows as u32 * self.term.ch;
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        let src = pixmap.data();
        // Pixels under images, which keep their colors in a dark preview.
        let keep = (self.invert && !self.invert_images).then(|| image_mask(&page.frame, slot.scale, pw, ph)).flatten();
        for y in 0..ph.min(h) {
            for x in 0..pw.min(w) {
                let s = ((y * pw + x) * 4) as usize;
                let d = ((y * w + x) * 3) as usize;
                let invert = self.invert && !keep.as_ref().is_some_and(|m| m[(y * pw + x) as usize]);
                // Premultiplied alpha: put it over white, then maybe invert.
                let a = src[s + 3];
                for c in 0..3 {
                    let v = src[s + c].saturating_add(255 - a);
                    rgb[d + c] = if invert { 255 - v } else { v };
                }
            }
        }
        paint_highlights(&mut rgb, w, h, slot.scale, self.search.highlights(i));
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        let t2 = Instant::now();
        kitty::upload(out, id, w, h, &rgb).ok()?;
        let dt = &mut self.draw_times;
        dt.pages += 1;
        dt.render += t1 - t0;
        dt.convert += t2 - t1;
        dt.encode += t2.elapsed();
        self.images.insert(slot.key, Image { id, bytes: rgb.len() });
        Some(id)
    }

    /// Free the pages furthest from the view while the store holds more than
    /// the budget. Terminals limit how much they keep, Rex's iPad app among
    /// them, so a long document can't hold every page it has shown.
    fn evict(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
        let mut total: usize = self.images.values().map(|i| i.bytes).sum();
        if total <= self.image_budget {
            return Ok(());
        }
        let (top, bottom) = (self.scroll, self.scroll + self.view_rows());
        let mut far: Vec<(usize, u128)> = self
            .slots
            .iter()
            .filter(|s| self.images.get(&s.key).is_some_and(|i| !self.placed.contains(&i.id)))
            .map(|s| {
                let end = s.top + s.rows as usize;
                (if end <= top { top - end } else { s.top.saturating_sub(bottom) }, s.key)
            })
            .collect();
        far.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, key) in far {
            if total <= self.image_budget {
                break;
            }
            if let Some(img) = self.images.remove(&key) {
                kitty::delete(out, img.id)?;
                total -= img.bytes;
            }
        }
        Ok(())
    }

    fn draw(&mut self) -> io::Result<()> {
        self.dirty = false;
        self.draw_times = DrawTimes::default();
        // Synchronized output: the terminal shows the whole frame at once.
        // Terminals without it ignore the sequence.
        let mut out = b"\x1b[?2026h".to_vec();
        let t = self.term;
        let view = self.view_rows();
        let origin = self.x_origin();
        let mut shown = HashSet::new();
        for i in 0..self.slots.len() {
            let (top, rows) = (self.slots[i].top, self.slots[i].rows as usize);
            let start = top.max(self.scroll);
            let end = (top + rows).min(self.scroll + view);
            // Screen columns the page covers, cut to the pane.
            let left = origin + self.slots[i].col as isize;
            let right = left + self.slots[i].cols as isize;
            let (vl, vr) = (left.max(0), right.min(t.cols as isize));
            if start >= end || vl >= vr {
                continue;
            }
            let Some(id) = self.ensure_image(&mut out, i) else { continue };
            kitty::place(&mut out, &kitty::Placement {
                id,
                col: vl as u16,
                row: (start - self.scroll) as u16,
                x: ((vl - left) as u32) * t.cw,
                y: ((start - top) as u32) * t.ch,
                w: ((vr - vl) as u32) * t.cw,
                h: ((end - start) as u32) * t.ch,
                cols: (vr - vl) as u16,
                rows: (end - start) as u16,
            })?;
            shown.insert(id);
        }
        for id in self.placed.difference(&shown) {
            kitty::hide(&mut out, *id)?;
        }
        self.placed = shown;
        // The new pages are placed, so the old ones can go.
        for id in self.stale.drain(..) {
            kitty::delete(&mut out, id)?;
        }
        self.evict(&mut out)?;

        // Errors above the status line, then the status line. Clear the rows
        // the last draw's errors used first.
        for k in 0..self.error_rows {
            write!(out, "\x1b[{};1H\x1b[2K", (t.rows as usize).saturating_sub(1 + k))?;
        }
        self.error_rows = self.errors.len().min(3);
        for (k, e) in self.errors.iter().take(3).enumerate() {
            let row = view + k + 1;
            write!(out, "\x1b[{row};1H\x1b[2K\x1b[31m{}\x1b[0m", clip(&e.text, t.cols as usize))?;
        }
        let status = self.status_line();
        write!(out, "\x1b[{};1H\x1b[2K{status}", t.rows)?;
        if self.doc.is_none() && self.errors.is_empty() {
            write!(out, "\x1b[1;1H\x1b[2mCompiling…\x1b[0m")?;
            self.placeholder = true;
        } else if self.placeholder {
            write!(out, "\x1b[1;1H\x1b[2K")?;
            self.placeholder = false;
        }
        out.extend_from_slice(b"\x1b[?2026l");
        let t0 = Instant::now();
        let mut stdout = io::stdout().lock();
        stdout.write_all(&out)?;
        stdout.flush()?;
        if self.draw_times.pages > 0 {
            self.draw_times.write = t0.elapsed();
            self.draw_times.bytes = out.len();
            self.last_times = Some(self.draw_times);
            // The status line went out before the write was timed: draw it
            // again with the whole story.
            self.dirty |= self.show_times;
        }
        Ok(())
    }

    /// Where the time went, for the status line: the last compile, then the
    /// last draw that rendered pages.
    fn times_text(&self) -> String {
        let ms = |d: Duration| d.as_millis();
        let mut s = format!("compile {}ms", self.compile_ms);
        if let Some(t) = &self.last_times {
            s.push_str(&format!(
                "  render {}p {}ms  convert {}ms  encode {}ms  write {}ms {:.1}MB",
                t.pages,
                ms(t.render),
                ms(t.convert),
                ms(t.encode),
                ms(t.write),
                t.bytes as f64 / (1 << 20) as f64,
            ));
        }
        s
    }

    fn status_line(&mut self) -> String {
        let cols = self.term.cols as usize;
        if let Some(input) = &self.input {
            let n = self.search.matches.len();
            let count = match (n, self.search.current) {
                _ if input.text.is_empty() => String::new(),
                (0, _) => "  \x1b[31mno matches\x1b[0m".to_string(),
                (n, Some(c)) => format!("  \x1b[2m{}/{n}\x1b[0m", c + 1),
                (n, None) => format!("  \x1b[2m{n}\x1b[0m"),
            };
            // Show the end of a query too long for the line.
            let room = cols.saturating_sub(16).max(1);
            let chars: Vec<char> = input.text.chars().filter(|c| !c.is_control()).collect();
            let shown: String = chars[chars.len().saturating_sub(room)..].iter().collect();
            return format!(" /{shown}\x1b[7m \x1b[0m{count}");
        }
        let n = self.slots.len();
        let left = if n > 0 {
            format!(" {}  {}/{n}", file_name(&self.main), self.current_page() + 1)
        } else {
            format!(" {}", file_name(&self.main))
        };
        let left_len = left.chars().count();
        if let Some((msg, at)) = &self.message {
            if at.elapsed() < Duration::from_secs(4) {
                return format!("\x1b[2m{left}\x1b[0m  {}", clip(msg, cols.saturating_sub(left_len + 2)));
            }
            self.message = None;
        }
        if self.show_times {
            let s = self.times_text();
            return format!("\x1b[2m{left}\x1b[0m  {}", clip(&s, cols.saturating_sub(left_len + 2)));
        }
        let (state, state_len) = if !self.errors.is_empty() {
            let s = format!("✗ {} error{}", self.errors.len(), if self.errors.len() == 1 { "" } else { "s" });
            let l = s.chars().count();
            (format!("\x1b[31m{s}\x1b[0m"), l)
        } else if !self.warnings.is_empty() {
            let s = format!("⚠ {}  {}ms", self.warnings.len(), self.compile_ms);
            let l = s.chars().count();
            (format!("\x1b[33m{s}\x1b[0m"), l)
        } else {
            let s = format!("✓ {}ms", self.compile_ms);
            let l = s.chars().count();
            (format!("\x1b[32m{s}\x1b[0m"), l)
        };
        let mut flags = String::new();
        if self.fit == Fit::Page {
            flags.push_str("  page");
        }
        if (self.zoom - 1.0).abs() > 1e-6 {
            flags.push_str(&format!("  {}%", (self.zoom * 100.0).round()));
        }
        if self.center {
            flags.push_str("  center");
        }
        if self.invert {
            flags.push_str("  dark");
        }
        if !self.follow {
            flags.push_str("  nofollow");
        }
        if self.search.active() {
            let n = self.search.matches.len();
            let at = self.search.current.map_or(String::new(), |c| format!("{}/", c + 1));
            flags.push_str(&format!("  /{} {at}{n}", clip(&self.search.query, 20)));
        }
        let used = left_len + 2 + state_len + flags.chars().count();
        let hint = [
            "  j/k scroll  +/- zoom  n/p page  / search  w fit  c center  i dark  f follow  q quit",
            "  j/k scroll  +/- zoom  n/p page  / search  q quit",
            "",
        ]
        .into_iter()
        .find(|h| used + h.len() <= cols)
        .unwrap_or("");
        format!("\x1b[2m{left}\x1b[0m  {state}\x1b[2m{flags}{hint}\x1b[0m")
    }

    fn click(&mut self, col: u16, row: u16) {
        let Some(doc) = &self.doc else { return };
        let doc_row = self.scroll + row as usize;
        let doc_col = col as isize - self.x_origin();
        let Some(i) = self.slots.iter().position(|s| s.top <= doc_row && doc_row < s.top + s.rows as usize) else {
            return;
        };
        let s = &self.slots[i];
        let page_col = doc_col - s.col as isize;
        if page_col < 0 || page_col >= s.cols as isize {
            return;
        }
        let x = ((page_col as u32 * self.term.cw) as f64 + self.term.cw as f64 / 2.0) / s.scale;
        let y = (((doc_row - s.top) as u32 * self.term.ch) as f64 + self.term.ch as f64 / 2.0) / s.scale;
        let pos = PagedPosition { page: NonZeroUsize::new(i + 1).unwrap(), point: Point::new(Abs::pt(x), Abs::pt(y)) };
        match typst_ide::jump_from_click(&self.world, doc, &pos) {
            Some(Jump::File(id, offset)) => {
                if let Some((path, line, col)) = place(&self.world, id, offset) {
                    self.editor.goto(path, line, col);
                }
            }
            Some(Jump::Position(p)) => self.reveal(&p, true),
            Some(Jump::Url(url)) => self.notify(format!("link: {}", url.as_str())),
            None => {}
        }
    }

    /// Scroll to where the editor's cursor is in the document.
    fn on_cursor(&mut self, path: &Path, line: usize, col: usize) {
        let (Some(doc), Some(id)) = (&self.doc, self.world.id(path)) else { return };
        let Ok(source) = self.world.source(id) else { return };
        let lines = source.lines();
        let Some(start) = lines.line_to_byte(line.saturating_sub(1)) else { return };
        let byte = (start + col.saturating_sub(1)).min(source.text().len());
        if let Some(pos) = typst_ide::jump_from_cursor(doc, &source, byte).into_iter().next() {
            self.reveal(&pos, false);
        }
    }

    /// Returns false to quit.
    fn key(&mut self, k: KeyEvent) -> bool {
        if k.kind == KeyEventKind::Release {
            return true;
        }
        if self.input.is_some() {
            self.search_key(k);
            return true;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let half = (self.view_rows() / 2).max(1) as isize;
        let full = self.view_rows().saturating_sub(2).max(1) as isize;
        let hstep = (self.term.cols as isize / 8).max(2);
        let wide = self.content_cols > self.term.cols as usize;
        match k.code {
            KeyCode::Char('q') => return false,
            KeyCode::Char('c') if ctrl => return false,
            KeyCode::Char('d') if ctrl => self.scroll_by(half),
            KeyCode::Char('u') if ctrl => self.scroll_by(-half),
            KeyCode::Char('j') | KeyCode::Down => self.scroll_by(3),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_by(-3),
            KeyCode::Char(' ') | KeyCode::PageDown => self.scroll_by(full),
            KeyCode::Char('b') | KeyCode::PageUp => self.scroll_by(-full),
            KeyCode::Char('g') | KeyCode::Home => self.goto_page(0),
            KeyCode::Char('G') | KeyCode::End => {
                self.scroll = self.max_scroll();
                self.dirty = true;
            }
            // Left and right scroll sideways when zoomed pages are wider
            // than the pane, else turn pages.
            KeyCode::Char('h') => self.hscroll_by(-hstep),
            KeyCode::Char('l') => self.hscroll_by(hstep),
            KeyCode::Left if wide => self.hscroll_by(-hstep),
            KeyCode::Right if wide => self.hscroll_by(hstep),
            KeyCode::Char('/') => self.begin_search(),
            // With a search on, n and N go through its matches, and Esc
            // turns it off. J and K always turn pages.
            KeyCode::Char('n') if self.search.active() => self.step_match(false),
            KeyCode::Char('N') if self.search.active() => self.step_match(true),
            KeyCode::Esc if self.search.active() => {
                self.search.clear();
                self.relayout();
                self.dirty = true;
            }
            KeyCode::Char('n') | KeyCode::Char('J') | KeyCode::Right => self.goto_page(self.current_page() + 1),
            KeyCode::Char('p') | KeyCode::Char('K') | KeyCode::Left => {
                self.goto_page(self.current_page().saturating_sub(1))
            }
            KeyCode::Char('+') | KeyCode::Char('=') => self.set_zoom(self.zoom * ZOOM_STEP),
            KeyCode::Char('-') | KeyCode::Char('_') => self.set_zoom(self.zoom / ZOOM_STEP),
            KeyCode::Char('0') => self.set_zoom(1.0),
            KeyCode::Char('w') => {
                let page = self.current_page();
                self.fit = if self.fit == Fit::Width { Fit::Page } else { Fit::Width };
                self.zoom = 1.0;
                self.hscroll = 0;
                self.relayout();
                self.goto_page(page);
            }
            KeyCode::Char('e') => self.goto_problem(),
            KeyCode::Char('c') => {
                self.center = !self.center;
                self.notify(if self.center { "keeping the cursor centered" } else { "not centering the cursor" });
            }
            KeyCode::Char('i') => {
                self.invert = !self.invert;
                self.relayout();
                self.dirty = true;
            }
            KeyCode::Char('I') => {
                self.invert_images = !self.invert_images;
                if self.invert {
                    self.relayout();
                }
                self.notify(if self.invert_images {
                    "inverting images in the dark preview"
                } else {
                    "images keep their colors in the dark preview"
                });
            }
            KeyCode::Char('t') => {
                self.show_times = !self.show_times;
                self.dirty = true;
            }
            KeyCode::Char('f') => {
                self.follow = !self.follow;
                self.notify(if self.follow { "following the cursor" } else { "not following the cursor" });
            }
            // Recompile, and send every page to the terminal again, in case
            // it dropped some.
            KeyCode::Char('r') => {
                self.drop_images();
                self.world.reset();
                self.compile();
            }
            _ => {}
        }
        true
    }

    /// Forget every page in the terminal's image store and clear the screen,
    /// so the next draw renders and uploads them again.
    fn drop_images(&mut self) {
        let mut out = Vec::new();
        let _ = kitty::delete_all(&mut out);
        let _ = io::stdout().write_all(&out);
        self.images.clear();
        self.placed.clear();
        self.stale.clear();
        self.error_rows = 0;
        let _ = execute!(io::stdout(), terminal::Clear(terminal::ClearType::All));
        self.dirty = true;
    }

    fn resize(&mut self) {
        let page = self.current_page();
        let at_top = self.scroll == 0;
        self.term = Term::query();
        self.drop_images();
        self.relayout();
        if !at_top {
            self.goto_page(page);
        }
        self.dirty = true;
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

fn clip(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// Rex's program status (OSC 7501): shows whether the document compiles.
fn program_status(state: &str, msg: &str) {
    let b64 = base64::engine::general_purpose::STANDARD.encode(msg);
    let mut out = io::stdout().lock();
    let _ = write!(out, "\x1b]7501;state={state}:app=typst:msg={b64}\x1b\\");
    let _ = out.flush();
}

/// A rectangle on the page in points: left, top, right, bottom.
type Rect = [f64; 4];

/// Which pixels of a page rendered at `scale` lie under an image, or None if
/// it has no images.
fn image_mask(frame: &Frame, scale: f64, pw: u32, ph: u32) -> Option<Vec<bool>> {
    let mut rects = Vec::new();
    image_rects(frame, Transform::identity(), None, &mut rects);
    if rects.is_empty() {
        return None;
    }
    let mut mask = vec![false; (pw * ph) as usize];
    for [l, t, r, b] in rects {
        let px = |v: f64, max: u32| ((v * scale).round().max(0.0) as u32).min(max);
        let (x0, x1, y0, y1) = (px(l, pw), px(r, pw), px(t, ph), px(b, ph));
        for y in y0..y1 {
            mask[(y * pw + x0) as usize..(y * pw + x1) as usize].fill(true);
        }
    }
    Some(mask)
}

/// Tint the boxes of search matches on a rendered page: yellow, and orange
/// for the current match.
fn paint_highlights(rgb: &mut [u8], w: u32, h: u32, scale: f64, marks: impl Iterator<Item = (Rect, bool)>) {
    for ([l, t, r, b], current) in marks {
        let px = |v: f64, max: u32| ((v * scale).round().max(0.0) as u32).min(max);
        // A pixel of room around the text.
        let (x0, x1) = (px(l, w).saturating_sub(1), (px(r, w) + 1).min(w));
        let (y0, y1) = (px(t, h).saturating_sub(1), (px(b, h) + 1).min(h));
        let (color, alpha): ([u8; 3], u16) = if current { ([255, 140, 0], 140) } else { ([255, 220, 0], 110) };
        for y in y0..y1 {
            for x in x0..x1 {
                let d = ((y * w + x) * 3) as usize;
                for c in 0..3 {
                    let v = rgb[d + c] as u16;
                    rgb[d + c] = ((v * (255 - alpha) + color[c] as u16 * alpha) / 255) as u8;
                }
            }
        }
    }
}

/// The bounding boxes of a frame's images on the page, cut to the clipped
/// groups they're in. A rotated image counts as its whole bounding box.
fn image_rects(frame: &Frame, ts: Transform, clip: Option<Rect>, out: &mut Vec<Rect>) {
    let bbox = |ts: Transform, size: Size| -> Rect {
        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].map(|(fx, fy)| {
            Point::new(size.x * fx, size.y * fy).transform(ts)
        });
        let xs = corners.map(|p| p.x.to_pt());
        let ys = corners.map(|p| p.y.to_pt());
        let fold = |v: [f64; 4], f: fn(f64, f64) -> f64| v.into_iter().reduce(f).unwrap_or(0.0);
        [fold(xs, f64::min), fold(ys, f64::min), fold(xs, f64::max), fold(ys, f64::max)]
    };
    let cut = |r: Rect, c: Option<Rect>| match c {
        Some(c) => [r[0].max(c[0]), r[1].max(c[1]), r[2].min(c[2]), r[3].min(c[3])],
        None => r,
    };
    for (pos, item) in frame.items() {
        let at = ts.pre_concat(Transform::translate(pos.x, pos.y));
        match item {
            FrameItem::Group(group) => {
                let inner = at.pre_concat(group.transform);
                let clip = match group.clip {
                    Some(_) => Some(cut(bbox(inner, group.frame.size()), clip)),
                    None => clip,
                };
                image_rects(&group.frame, inner, clip, out);
            }
            FrameItem::Image(_, size, _) => {
                let r = cut(bbox(at, *size), clip);
                if r[0] < r[2] && r[1] < r[3] {
                    out.push(r);
                }
            }
            _ => {}
        }
    }
}

fn pick_file(args: &Args, editor: &mut Editor) -> anyhow::Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    if let Some(f) = &args.file {
        return Ok(cwd.join(f));
    }
    if let Some(p) = editor.buffer_path().filter(|p| p.extension().is_some_and(|e| e == "typ")) {
        return Ok(p);
    }
    if let Some(p) = editor.argv_file() {
        return Ok(p);
    }
    if cwd.join("main.typ").is_file() {
        return Ok(cwd.join("main.typ"));
    }
    let typs: Vec<PathBuf> = std::fs::read_dir(&cwd)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "typ") && p.is_file())
        .collect();
    match typs.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("No Typst file found in {}. Open one in the editor, or pass a file.", cwd.display()),
        _ => bail!("Several .typ files in {} and no main.typ. Pass the file to preview.", cwd.display()),
    }
}

fn main() {
    let args = Args::parse();
    if let Some(r) = &args.remote {
        let result = match r[0].parse::<u32>() {
            Ok(pid) => remote::client(pid, &r[1]),
            Err(_) => Err(anyhow::anyhow!("{} isn't a process ID", r[0])),
        };
        if let Err(err) = result {
            eprintln!("rex-typst: {err:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(err) = start(&args) {
        restore();
        eprintln!("\x1b[31mrex-typst: {err:#}\x1b[0m");
        // In a pane of its own, keep the reason on screen until a key. Any
        // key, so the q that typst_close sends closes it too.
        if std::io::IsTerminal::is_terminal(&io::stdin()) && args.editor_block.is_some() {
            eprintln!("Press any key to close.");
            if terminal::enable_raw_mode().is_ok() {
                while let Ok(ev) = event::read() {
                    if matches!(ev, Event::Key(k) if k.kind != KeyEventKind::Release) {
                        break;
                    }
                }
                let _ = terminal::disable_raw_mode();
            }
        }
        std::process::exit(1);
    }
}

fn start(args: &Args) -> anyhow::Result<()> {
    let mut editor = Editor::new(args.editor_block.clone(), args.nvim.clone(), !args.no_focus_editor);
    let open = pick_file(args, &mut editor)?.canonicalize().context("the Typst file doesn't exist")?;
    let root = match &args.root {
        Some(r) => r.canonicalize()?,
        None => world::find_root(&open).canonicalize()?,
    };
    // A chapter previews the whole document it's in, unless asked for itself.
    let main = if args.file.is_some() { open.clone() } else { project::main_of(&root, &open) };
    let world = TypstWorld::new(root, &main)?;
    let (editor, editor_rx) = editor.spawn();

    let (fs_tx, fs_rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let watcher = notify::recommended_watcher(fs_tx)?;

    // Leave the terminal as we found it, even on a panic.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    terminal::enable_raw_mode()?;
    // crossterm installs its SIGWINCH handler on the first poll. Do it now:
    // Rex sends the pane's real size about a second after it opens, often
    // while the first compile is running, and a signal before the handler
    // exists is lost.
    let _ = event::poll(Duration::ZERO);
    execute!(io::stdout(), terminal::EnterAlternateScreen, cursor::Hide, event::EnableMouseCapture)?;
    // No autowrap: a line that runs past the last column of the last row
    // would scroll the screen, and the pages with it.
    print!("\x1b[?7l\x1b]2;typst · {}\x1b\\", file_name(&main));

    let mut app = App {
        world,
        main,
        doc: None,
        page_hashes: Vec::new(),
        errors: Vec::new(),
        warnings: Vec::new(),
        next_problem: 0,
        compile_ms: 0,
        term: Term::query(),
        scroll: 0,
        hscroll: 0,
        fit: if args.fit_page { Fit::Page } else { Fit::Width },
        zoom: 1.0,
        invert: args.invert,
        invert_images: args.invert_images,
        follow: !args.no_follow,
        search_jump: !args.no_search_jump,
        center: args.center,
        slots: Vec::new(),
        total_rows: 0,
        content_cols: 0,
        images: HashMap::new(),
        image_budget: args.image_mb.saturating_mul(1 << 20),
        next_id: 0,
        placed: HashSet::new(),
        stale: Vec::new(),
        message: None,
        editor,
        watcher,
        watched: HashSet::new(),
        deps: HashSet::new(),
        overlaid: HashSet::new(),
        placeholder: false,
        error_rows: 0,
        search: Search::default(),
        input: None,
        remote_saved: None,
        dirty: true,
        show_times: false,
        draw_times: DrawTimes::default(),
        last_times: None,
    };
    if app.main != open {
        app.notify(format!("previewing {}, which includes {}", file_name(&app.main), file_name(&open)));
    }
    let (_listener, remote_rx) = match remote::listen() {
        Some((l, rx)) => (Some(l), Some(rx)),
        None => (None, None),
    };
    let result = run(&mut app, &editor_rx, &fs_rx, remote_rx.as_ref());
    restore();
    program_status("clear", "");
    result
}

fn run(
    app: &mut App,
    editor_rx: &Receiver<FromEditor>,
    fs_rx: &Receiver<notify::Result<notify::Event>>,
    remote_rx: Option<&Receiver<remote::Request>>,
) -> anyhow::Result<()> {
    app.draw()?;
    app.compile();
    let mut changed_at: Option<Instant> = None;
    loop {
        // In case a resize signal was missed anyway (one that came while
        // the fonts were loading, say), check the size itself. It's one ioctl.
        if terminal::size().is_ok_and(|(c, r)| (c.max(1), r.max(2)) != (app.term.cols, app.term.rows)) {
            app.resize();
        }
        if event::poll(Duration::from_millis(25))? {
            match event::read()? {
                Event::Key(k) => {
                    if !app.key(k) {
                        return Ok(());
                    }
                }
                Event::Mouse(m) => match m.kind {
                    // Ctrl-wheel zooms; shift-wheel scrolls sideways.
                    MouseEventKind::ScrollUp if m.modifiers.contains(KeyModifiers::CONTROL) => {
                        app.set_zoom(app.zoom * ZOOM_STEP)
                    }
                    MouseEventKind::ScrollDown if m.modifiers.contains(KeyModifiers::CONTROL) => {
                        app.set_zoom(app.zoom / ZOOM_STEP)
                    }
                    MouseEventKind::ScrollUp if m.modifiers.contains(KeyModifiers::SHIFT) => app.hscroll_by(-3),
                    MouseEventKind::ScrollDown if m.modifiers.contains(KeyModifiers::SHIFT) => app.hscroll_by(3),
                    MouseEventKind::ScrollLeft => app.hscroll_by(-3),
                    MouseEventKind::ScrollRight => app.hscroll_by(3),
                    MouseEventKind::ScrollDown => app.scroll_by(3),
                    MouseEventKind::ScrollUp => app.scroll_by(-3),
                    MouseEventKind::Down(MouseButton::Left) => app.click(m.column, m.row),
                    _ => {}
                },
                Event::Resize(..) => app.resize(),
                _ => {}
            }
        }

        // Unsaved edits, saves, and cursor moves from Neovim. Take them all,
        // then compile once.
        let mut cursor = None;
        let mut edited = false;
        while let Ok(msg) = editor_rx.try_recv() {
            match msg {
                FromEditor::Status(s) => app.notify(s),
                FromEditor::Clean(path) => edited |= app.overlaid.remove(&path) && app.world.clear_overlay(&path),
                FromEditor::Gone => {
                    for path in std::mem::take(&mut app.overlaid) {
                        edited |= app.world.clear_overlay(&path);
                    }
                }
                FromEditor::Snapshot(s) => {
                    if s.path.extension().is_some_and(|e| e == "typ") && app.world.id(&s.path).is_some() {
                        edited |= match (s.modified, s.text) {
                            (true, Some(text)) => {
                                app.overlaid.insert(s.path.clone());
                                app.world.set_overlay(s.path.clone(), text)
                            }
                            (false, _) => app.overlaid.remove(&s.path) && app.world.clear_overlay(&s.path),
                            _ => false,
                        };
                        // Don't scroll the preview back to where it sent us.
                        cursor = (!s.jumped).then_some((s.path, s.line, s.col));
                    }
                }
            }
        }
        if edited {
            app.world.reset();
            app.compile();
        }
        if let Some((path, line, col)) = cursor {
            if app.follow {
                app.on_cursor(&path, line, col);
            }
        }

        // Requests from Rex actions.
        while let Some(req) = remote_rx.and_then(|rx| rx.try_recv().ok()) {
            let reply = app.remote(&req.body);
            let _ = req.reply.send(reply);
        }

        // Saved files.
        while let Ok(ev) = fs_rx.try_recv() {
            if let Ok(ev) = ev {
                if ev.paths.iter().any(|p| app.deps.contains(p)) {
                    changed_at = Some(Instant::now());
                }
            }
        }
        // Let a burst of writes settle before compiling.
        if changed_at.is_some_and(|t| t.elapsed() > Duration::from_millis(40)) {
            changed_at = None;
            app.world.reset();
            app.compile();
        }

        if app.message.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(4)) {
            app.dirty = true;
        }
        if app.dirty {
            app.draw()?;
        }
    }
}

fn restore() {
    let mut out = Vec::new();
    let _ = kitty::delete_all(&mut out);
    let mut stdout = io::stdout();
    let _ = stdout.write_all(&out);
    let _ = stdout.write_all(b"\x1b[?7h");
    let _ = execute!(stdout, event::DisableMouseCapture, cursor::Show, terminal::LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small document compiled in a directory of its own, with its page
    /// hashes. `name` keeps tests running side by side apart.
    fn sample(name: &str) -> (PathBuf, TypstWorld, PagedDocument, Vec<u128>) {
        let dir = std::env::temp_dir().join(format!("rex-typst-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join("main.typ");
        std::fs::write(
            &main,
            "#set page(width: 12cm, height: auto, margin: 1cm, numbering: \"1\")\n\
             = Fish and ships\n\
             The first fish swam. A #text(fill: blue)[Fish] in a\n\
             #rotate(90deg)[fish] box, and the efficient fisherman.\n\
             $ \"fish\" + x $\n\
             #pagebreak()\n\
             Ships and more fish across the page break. Naïve otter. \
             #link(\"https://example.com\")[A walrus.]",
        )
        .unwrap();
        let world = TypstWorld::new(dir.clone(), &main).unwrap();
        let doc = typst::compile::<PagedDocument>(&world).output.unwrap();
        let hashes: Vec<u128> = doc.pages().iter().map(hash128).collect();
        (dir, world, doc, hashes)
    }

    /// Compile a small document, search it, and write the first page with
    /// its highlights to $REX_TYPST_PNG when that's set, to look at.
    #[test]
    fn search_finds_and_highlights() {
        let (dir, _world, doc, hashes) = sample("search");

        let mut s = Search::default();
        s.run(Some(&doc), &hashes, "fish");
        // fish ×7 on page 1 (heading, first, Fish, rotated, fisherman, math),
        // counted below; one on page 2.
        let per_page = |p| s.matches.iter().filter(|m| m.page == p).count();
        assert_eq!(per_page(1), 1, "page 2");
        assert!(per_page(0) >= 5, "page 1 has {}", per_page(0));
        // Smartcase: a capital makes it exact.
        s.run(Some(&doc), &hashes, "Fish");
        assert_eq!(s.matches.len(), 2, "heading and the blue one");
        // A query across a run boundary and a ligature ("ffi" in efficient).
        s.run(Some(&doc), &hashes, "efficient fisher");
        assert_eq!(s.matches.len(), 1);
        s.run(Some(&doc), &hashes, "and more");
        assert_eq!(s.matches.len(), 1);
        assert_eq!(s.matches[0].page, 1);
        s.run(Some(&doc), &hashes, "zebra");
        assert!(s.matches.is_empty());

        if let Ok(out) = std::env::var("REX_TYPST_PNG") {
            s.run(Some(&doc), &hashes, "fish");
            s.current = Some(1);
            let scale = 3.0;
            let page = &doc.pages()[0];
            let pm = typst_render::render(page, &typst_render::RenderOptions { pixel_per_pt: Scalar::new(scale), render_bleed: false });
            let (w, h) = (pm.width(), pm.height());
            let mut rgb: Vec<u8> = pm.data().chunks(4).flat_map(|p| [0, 1, 2].map(|c| p[c].saturating_add(255 - p[3]))).collect();
            paint_highlights(&mut rgb, w, h, scale, s.highlights(0));
            let pm2 = tiny_skia_pixmap(w, h, &rgb);
            pm2.save_png(&out).unwrap();
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A match goes to the line and byte column its text starts at in the
    /// source, which is where following a match puts the editor's cursor.
    #[test]
    fn match_resolves_to_source() {
        let (dir, world, doc, hashes) = sample("place");
        let main = dir.join("main.typ").canonicalize().unwrap();
        let mut s = Search::default();
        let mut places = |query: &str| -> Vec<Option<(usize, usize)>> {
            s.run(Some(&doc), &hashes, query);
            s.matches
                .iter()
                .map(|m| {
                    match_place(&world, &doc, m).map(|(path, line, col)| {
                        assert_eq!(path.canonicalize().unwrap(), main);
                        (line, col)
                    })
                })
                .collect()
        };
        // Plain text, part way along a line.
        assert_eq!(places("first fish"), [Some((3, 5))]);
        // The heading after its marker, then inside the content block.
        assert_eq!(places("Fish"), [Some((2, 3)), Some((3, 42))]);
        // A later line, on the second page.
        assert_eq!(places("and more"), [Some((7, 7))]);
        // Columns count bytes: the ï before it is two.
        assert_eq!(places("otter"), [Some((7, 51))]);
        // Page numbers have no source behind them.
        assert_eq!(places("2"), [None]);
        // Text in a link is a jump to the link, not to its source.
        assert_eq!(places("walrus"), [None]);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn tiny_skia_pixmap(w: u32, h: u32, rgb: &[u8]) -> tiny_skia::Pixmap {
        let mut pm = tiny_skia::Pixmap::new(w, h).unwrap();
        for (d, s) in pm.data_mut().chunks_mut(4).zip(rgb.chunks(3)) {
            d.copy_from_slice(&[s[0], s[1], s[2], 255]);
        }
        pm
    }
}
