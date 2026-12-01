//! Find text in the compiled pages, and where on the page each match is.

use std::collections::HashMap;

use typst::layout::{Frame, FrameItem, Point, Transform};
use typst::utils::hash128;
use typst_layout::PagedDocument;

/// A rectangle on the page in points: left, top, right, bottom.
pub type Rect = [f64; 4];

/// A page's text, one entry per character, with the box each character
/// covers. Spaces put between text runs have no box.
struct PageText {
    chars: Vec<char>,
    boxes: Vec<Option<Rect>>,
}

/// One match: the page it's on, 0-based, and its boxes, one per line it
/// covers.
pub struct Match {
    pub page: usize,
    pub rects: Vec<Rect>,
    /// Where it is in the page's text, for its snippet.
    hash: u128,
    at: usize,
    len: usize,
}

#[derive(Default)]
pub struct Search {
    pub query: String,
    pub matches: Vec<Match>,
    /// The match `n` and `N` move from.
    pub current: Option<usize>,
    /// Page text by page hash, so a recompile only reads the changed pages.
    texts: HashMap<u128, PageText>,
}

impl Search {
    pub fn active(&self) -> bool {
        !self.query.is_empty()
    }

    pub fn clear(&mut self) {
        self.query.clear();
        self.matches.clear();
        self.current = None;
    }

    /// Find `query` in the document. Case is ignored unless the query has a
    /// capital letter, as with Vim's smartcase. Keeps `current` in range but
    /// doesn't pick one; the caller does.
    pub fn run(&mut self, doc: Option<&PagedDocument>, hashes: &[u128], query: &str) {
        self.query = query.to_string();
        self.matches.clear();
        let Some(doc) = doc else {
            self.current = None;
            return;
        };
        let needle = normalize(query);
        if needle.is_empty() {
            self.current = None;
            return;
        }
        let fold = !query.chars().any(char::is_uppercase);
        let needle: Vec<char> = needle.into_iter().map(|c| if fold { lower(c) } else { c }).collect();
        self.texts.retain(|h, _| hashes.contains(h));
        for (i, page) in doc.pages().iter().enumerate() {
            let hash = hashes.get(i).copied().unwrap_or_else(|| hash128(page));
            let text = self.texts.entry(hash).or_insert_with(|| page_text(&page.frame));
            let hay: Vec<char> = text.chars.iter().map(|&c| if fold { lower(c) } else { c }).collect();
            let mut at = 0;
            while at + needle.len() <= hay.len() {
                if hay[at..at + needle.len()] == needle[..] {
                    let rects = merge(text.boxes[at..at + needle.len()].iter().flatten().copied());
                    if !rects.is_empty() {
                        self.matches.push(Match { page: i, rects, hash, at, len: needle.len() });
                    }
                    at += needle.len();
                } else {
                    at += 1;
                }
            }
        }
        self.current = match self.current {
            Some(c) if !self.matches.is_empty() => Some(c.min(self.matches.len() - 1)),
            _ => None,
        };
    }

    /// The text around a match, on one line, to list it by.
    pub fn snippet(&self, m: &Match) -> String {
        const BEFORE: usize = 30;
        const AFTER: usize = 60;
        let Some(text) = self.texts.get(&m.hash) else { return String::new() };
        let chars = &text.chars;
        let mut start = m.at.saturating_sub(BEFORE);
        let mut end = (m.at + m.len + AFTER).min(chars.len());
        // Start and end on word boundaries when there's one near.
        if start > 0 {
            if let Some(p) = chars[start..m.at].iter().position(|&c| c == ' ') {
                start += p + 1;
            }
        }
        if end < chars.len() {
            if let Some(p) = chars[m.at + m.len..end].iter().rposition(|&c| c == ' ') {
                end = m.at + m.len + p;
            }
        }
        let mut out = String::new();
        if start > 0 {
            out.push('…');
        }
        out.extend(&chars[start..end]);
        if end < chars.len() {
            out.push('…');
        }
        out
    }

    /// What a page's highlights look like, to key its rendered image by.
    pub fn page_key(&self, page: usize) -> u128 {
        if self.matches.is_empty() {
            return 0;
        }
        let mut parts: Vec<(u64, bool)> = Vec::new();
        for (i, m) in self.matches.iter().enumerate().filter(|(_, m)| m.page == page) {
            for r in &m.rects {
                parts.push((hash128(&r.map(f64::to_bits)) as u64, self.current == Some(i)));
            }
        }
        if parts.is_empty() { 0 } else { hash128(&parts) }
    }

    /// The highlights on a page: each box, and whether it's the current match.
    pub fn highlights(&self, page: usize) -> impl Iterator<Item = (Rect, bool)> + '_ {
        self.matches
            .iter()
            .enumerate()
            .filter(move |(_, m)| m.page == page)
            .flat_map(move |(i, m)| m.rects.iter().map(move |r| (*r, self.current == Some(i))))
    }
}

/// Whitespace runs become one space, so a query matches across line breaks.
fn normalize(s: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    for c in s.chars() {
        if c.is_whitespace() {
            if out.last().is_some_and(|&l| l != ' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Lowercase one character as one character, so indices stay aligned.
fn lower(c: char) -> char {
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

/// Join character boxes into one box per line.
fn merge(boxes: impl Iterator<Item = Rect>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for b in boxes {
        if let Some(last) = out.last_mut() {
            let h = (last[3] - last[1]).max(b[3] - b[1]);
            let same_line = (last[1] - b[1]).abs() < h * 0.5 && b[0] >= last[0] - h;
            // Rotated text: the boxes stack, touching, one above the other.
            let stacked = b[0] < last[2] && last[0] < b[2] && b[1] <= last[3] + 0.5 && last[1] <= b[3] + 0.5;
            if same_line || stacked {
                *last = [last[0].min(b[0]), last[1].min(b[1]), last[2].max(b[2]), last[3].max(b[3])];
                continue;
            }
        }
        out.push(b);
    }
    out
}

fn page_text(frame: &Frame) -> PageText {
    let mut text = PageText { chars: Vec::new(), boxes: Vec::new() };
    collect(frame, Transform::identity(), &mut text);
    while text.chars.last() == Some(&' ') {
        text.chars.pop();
        text.boxes.pop();
    }
    text
}

fn push(text: &mut PageText, c: char, b: Option<Rect>) {
    let c = if c.is_whitespace() { ' ' } else { c };
    // Soft hyphens are invisible, and a hyphen glyph Typst adds at a break
    // has no text of its own, so neither gets in the way of a match.
    if c == '\u{ad}' {
        return;
    }
    if c == ' ' && text.chars.last().is_none_or(|&l| l == ' ') {
        return;
    }
    text.chars.push(c);
    text.boxes.push(b);
}

fn collect(frame: &Frame, ts: Transform, text: &mut PageText) {
    for (pos, item) in frame.items() {
        let at = ts.pre_concat(Transform::translate(pos.x, pos.y));
        match item {
            FrameItem::Group(group) => collect(&group.frame, at.pre_concat(group.transform), text),
            FrameItem::Text(t) => {
                // Text runs are words or lines, so put a space between them.
                push(text, ' ', None);
                let size = t.size;
                let m = t.font.metrics();
                let (top, bottom) = (-m.ascender.at(size), -m.descender.at(size));
                let mut x = typst::layout::Abs::zero();
                let mut last_range = None;
                for g in &t.glyphs {
                    let range = g.range();
                    let s = t.text.get(range.clone()).unwrap_or("");
                    let n = s.chars().count();
                    let x0 = x + g.x_offset.at(size);
                    let w = g.x_advance.at(size);
                    x += w;
                    if n == 0 {
                        continue;
                    }
                    // Glyphs of one character, as with combining marks,
                    // widen the box the first one made.
                    if last_range.as_ref() == Some(&range) {
                        if let Some(Some(b)) = text.boxes.last_mut() {
                            let r = bbox(at, x0, x0 + w, top, bottom);
                            *b = [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])];
                        }
                        continue;
                    }
                    last_range = Some(range);
                    // A ligature splits its width between its characters.
                    let part = w / n as f64;
                    for (k, c) in s.chars().enumerate() {
                        let l = x0 + part * k as f64;
                        push(text, c, Some(bbox(at, l, l + part, top, bottom)));
                    }
                }
            }
            _ => {}
        }
    }
}

/// The box around a horizontal span of a text run, on the page.
fn bbox(ts: Transform, l: typst::layout::Abs, r: typst::layout::Abs, top: typst::layout::Abs, bottom: typst::layout::Abs) -> Rect {
    let corners = [(l, top), (r, top), (l, bottom), (r, bottom)].map(|(x, y)| Point::new(x, y).transform(ts));
    let xs = corners.map(|p| p.x.to_pt());
    let ys = corners.map(|p| p.y.to_pt());
    let fold = |v: [f64; 4], f: fn(f64, f64) -> f64| v.into_iter().reduce(f).unwrap_or(0.0);
    [fold(xs, f64::min), fold(ys, f64::min), fold(xs, f64::max), fold(ys, f64::max)]
}
