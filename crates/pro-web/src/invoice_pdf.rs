//! An invoice or a receipt as a PDF, one page.
//!
//! Drawn here from scratch with `pdf-writer`, the way the CMS draws those of a
//! store: Noto Sans is embedded, cut down to the letters used, so a name in
//! Greek or Vietnamese prints as it is written. A letter no font has becomes
//! a question mark.
use pdf_writer::types::{CidFontType, FontFlags, SystemInfo, UnicodeCmap};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref, Str, TextStr};
use std::collections::BTreeMap;
use std::io::Write as _;
use subsetter::GlyphRemapper;
use ttf_parser::Face;

static REGULAR: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");
static BOLD: &[u8] = include_bytes!("../assets/fonts/NotoSans-Bold.ttf");
static BENGALI: &[u8] = include_bytes!("../assets/fonts/NotoSansBengali-Regular.ttf");

/// What is printed, already in words.
#[derive(Debug, Clone, Default)]
pub struct Document {
    /// “Invoice”, “Receipt” or “Refund”.
    pub title: String,
    pub number: String,
    /// Name first.
    pub from: Vec<String>,
    pub to: Vec<String>,
    /// Date and so on, on the right.
    pub details: Vec<(String, String)>,
    /// What it is for, and the amount before tax.
    pub line: (String, String, String),
    /// Subtotal, tax; the last one is the total.
    pub sums: Vec<(String, String)>,
    /// Paragraphs under the sums.
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// fonts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Weight {
    Regular,
    Bold,
}

struct Slot {
    resource: &'static [u8],
    base: &'static str,
    data: &'static [u8],
    face: Face<'static>,
    remap: GlyphRemapper,
    /// new glyph id → the text it stands for, for the ToUnicode map
    chars: BTreeMap<u16, char>,
    /// new glyph id → advance width in thousandths of an em
    widths: BTreeMap<u16, f32>,
}

impl Slot {
    fn new(resource: &'static [u8], base: &'static str, data: &'static [u8]) -> Slot {
        let face = Face::parse(data, 0).expect("bundled font parses");
        Slot {
            resource,
            base,
            data,
            face,
            remap: GlyphRemapper::new(),
            chars: BTreeMap::new(),
            widths: BTreeMap::new(),
        }
    }
    fn upem(&self) -> f32 {
        self.face.units_per_em() as f32
    }
    fn advance(&self, gid: u16) -> f32 {
        self.face.glyph_hor_advance(ttf_parser::GlyphId(gid)).unwrap_or(0) as f32 / self.upem()
    }
}

struct Fonts {
    slots: Vec<Slot>,
}

const REG: usize = 0;
const BLD: usize = 1;
const BEN: usize = 2;

impl Fonts {
    fn new() -> Fonts {
        Fonts {
            slots: vec![
                Slot::new(b"F1", "NotoSans-Regular", REGULAR),
                Slot::new(b"F2", "NotoSans-Bold", BOLD),
                Slot::new(b"F3", "NotoSansBengali-Regular", BENGALI),
            ],
        }
    }

    /// The font and glyph for one character: the weight's own font, then the
    /// fallback, then a question mark.
    fn pick(&self, c: char, w: Weight) -> (usize, u16) {
        let first = if w == Weight::Bold { BLD } else { REG };
        for slot in [first, BEN] {
            if let Some(g) = self.slots[slot].face.glyph_index(c) {
                return (slot, g.0);
            }
        }
        (first, self.slots[first].face.glyph_index('?').map(|g| g.0).unwrap_or(0))
    }

    /// Width of `s` at `size` points.
    fn width(&self, s: &str, size: f32, w: Weight) -> f32 {
        s.chars()
            .filter(|c| !c.is_control())
            .map(|c| {
                let (slot, g) = self.pick(c, w);
                self.slots[slot].advance(g)
            })
            .sum::<f32>()
            * size
    }

    /// `s` as runs of (font, glyph codes), registering every glyph used.
    fn encode(&mut self, s: &str, w: Weight) -> Vec<(usize, Vec<u8>)> {
        let mut runs: Vec<(usize, Vec<u8>)> = Vec::new();
        for c in s.chars().filter(|c| !c.is_control()) {
            let (slot, old) = self.pick(c, w);
            let font = &mut self.slots[slot];
            let new = font.remap.remap(old);
            let adv = font.advance(old) * 1000.0;
            font.chars.entry(new).or_insert(c);
            font.widths.entry(new).or_insert(adv);
            match runs.last_mut() {
                Some((s, bytes)) if *s == slot => bytes.extend_from_slice(&new.to_be_bytes()),
                _ => runs.push((slot, new.to_be_bytes().to_vec())),
            }
        }
        runs
    }

    /// Greedy word wrap to `max` points. A word longer than a line is broken.
    fn wrap(&self, s: &str, size: f32, w: Weight, max: f32) -> Vec<String> {
        let mut out = Vec::new();
        for para in s.lines() {
            let mut line = String::new();
            for word in para.split_whitespace() {
                let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
                if self.width(&candidate, size, w) <= max {
                    line = candidate;
                    continue;
                }
                if !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                if self.width(word, size, w) <= max {
                    line = word.to_string();
                } else {
                    let mut piece = String::new();
                    for c in word.chars() {
                        piece.push(c);
                        if self.width(&piece, size, w) > max && piece.chars().count() > 1 {
                            let last = piece.pop().unwrap();
                            out.push(std::mem::take(&mut piece));
                            piece.push(last);
                        }
                    }
                    line = piece;
                }
            }
            out.push(line);
        }
        while out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        out
    }
}

// ---------------------------------------------------------------------------
// the page
// ---------------------------------------------------------------------------

type Rgb = (f32, f32, f32);
const INK: Rgb = (0.12, 0.12, 0.14);
const SOFT: Rgb = (0.40, 0.41, 0.45);
const LINE: Rgb = (0.86, 0.87, 0.89);
/// A4, in points.
const W: f32 = 595.28;
const H: f32 = 841.89;
const M: f32 = 52.0;

struct Sheet {
    fonts: Fonts,
    page: Content,
}

impl Sheet {
    fn text(&mut self, x: f32, top: f32, size: f32, w: Weight, colour: Rgb, s: &str) {
        if s.is_empty() {
            return;
        }
        let runs = self.fonts.encode(s, w);
        self.page.begin_text();
        self.page.set_fill_rgb(colour.0, colour.1, colour.2);
        self.page.next_line(x, H - top - size * 0.8);
        for (slot, bytes) in &runs {
            self.page.set_font(Name(self.fonts.slots[*slot].resource), size);
            self.page.show(Str(bytes));
        }
        self.page.end_text();
    }

    fn right(&mut self, right: f32, top: f32, size: f32, w: Weight, colour: Rgb, s: &str) {
        let width = self.fonts.width(s, size, w);
        self.text(right - width, top, size, w, colour, s);
    }

    fn rule(&mut self, x1: f32, x2: f32, top: f32, colour: Rgb) {
        self.page.set_stroke_rgb(colour.0, colour.1, colour.2);
        self.page.set_line_width(0.8);
        self.page.move_to(x1, H - top);
        self.page.line_to(x2, H - top);
        self.page.stroke();
    }

    /// Lines wrapped to `max`, at most `most` of them. Returns where they end.
    fn block(&mut self, x: f32, mut y: f32, max: f32, size: f32, w: Weight, colour: Rgb, s: &str, most: usize) -> f32 {
        for l in self.fonts.wrap(s, size, w, max).iter().take(most) {
            self.text(x, y, size, w, colour, l);
            y += size * 1.45;
        }
        y
    }
}

fn draw(s: &mut Sheet, d: &Document) {
    let right = W - M;
    let mut y = M;
    s.text(M, y, 26.0, Weight::Bold, INK, &d.title);
    s.right(right, y + 8.0, 11.0, Weight::Regular, SOFT, &d.number);
    y += 58.0;

    let half = (right - M) / 2.0 - 12.0;
    let mut ends = Vec::new();
    for (x, label, lines) in [(M, "From", &d.from), (M + half + 24.0, "To", &d.to)] {
        s.text(x, y, 9.0, Weight::Bold, SOFT, label);
        let mut at = y + 16.0;
        for (i, l) in lines.iter().filter(|l| !l.trim().is_empty()).take(10).enumerate() {
            let (w, colour) = if i == 0 { (Weight::Bold, INK) } else { (Weight::Regular, INK) };
            at = s.block(x, at, half, 10.0, w, colour, l, 2);
        }
        ends.push(at);
    }
    y = ends.into_iter().fold(y, f32::max) + 20.0;

    for (label, value) in &d.details {
        s.text(M, y, 10.0, Weight::Regular, SOFT, label);
        s.block(M + 110.0, y, right - M - 110.0, 10.0, Weight::Regular, INK, value, 1);
        y += 16.0;
    }
    y += 22.0;

    s.text(M, y, 9.0, Weight::Bold, SOFT, "Description");
    s.right(right, y, 9.0, Weight::Bold, SOFT, "Amount");
    y += 17.0;
    s.rule(M, right, y, LINE);
    y += 12.0;
    let (what, about, amount) = &d.line;
    s.right(right, y, 11.0, Weight::Regular, INK, amount);
    y = s.block(M, y, right - M - 120.0, 11.0, Weight::Bold, INK, what, 2);
    y = s.block(M, y, right - M - 120.0, 9.5, Weight::Regular, SOFT, about, 2);
    y += 10.0;
    s.rule(M, right, y, LINE);
    y += 14.0;

    let from = right - 220.0;
    for (i, (label, value)) in d.sums.iter().enumerate() {
        let last = i + 1 == d.sums.len();
        if last && i > 0 {
            s.rule(from, right, y, LINE);
            y += 9.0;
        }
        let (size, w) = if last { (12.5, Weight::Bold) } else { (10.5, Weight::Regular) };
        s.text(from, y, size, w, INK, label);
        s.right(right, y, size, w, INK, value);
        y += size * 1.7;
    }
    y += 26.0;
    for n in &d.notes {
        y = s.block(M, y, right - M, 9.5, Weight::Regular, SOFT, n, 8) + 7.0;
    }
}

fn deflate(bytes: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = e.write_all(bytes);
    e.finish().unwrap_or_default()
}

pub fn render(d: &Document) -> Vec<u8> {
    let mut sheet = Sheet { fonts: Fonts::new(), page: Content::new() };
    draw(&mut sheet, d);
    let Sheet { fonts, page } = sheet;
    let drawn = page.finish().to_vec();

    let mut pdf = Pdf::new();
    let mut next = 1i32;
    let mut alloc = || {
        let r = Ref::new(next);
        next += 1;
        r
    };
    let (catalog, tree, info, page_id, content_id) = (alloc(), alloc(), alloc(), alloc(), alloc());
    let used: Vec<usize> = (0..fonts.slots.len()).filter(|i| fonts.slots[*i].remap.num_gids() > 1).collect();
    let font_ids: Vec<(usize, Ref, Ref, Ref, Ref, Ref)> = used.iter().map(|i| (*i, alloc(), alloc(), alloc(), alloc(), alloc())).collect();

    pdf.catalog(catalog).pages(tree);
    pdf.pages(tree).kids([page_id]).count(1);
    pdf.document_info(info).title(TextStr(&format!("{} {}", d.title, d.number))).producer(TextStr("vuuut-pro"));
    {
        let mut page = pdf.page(page_id);
        page.media_box(Rect::new(0.0, 0.0, W, H));
        page.parent(tree);
        page.contents(content_id);
        let mut res = page.resources();
        {
            let mut f = res.fonts();
            for (slot, type0, ..) in &font_ids {
                f.pair(Name(fonts.slots[*slot].resource), *type0);
            }
        }
        res.finish();
        page.finish();
    }
    pdf.stream(content_id, &deflate(&drawn)).filter(Filter::FlateDecode);

    // Each font: Type0 → CIDFontType2 → descriptor → subset TrueType file,
    // plus the ToUnicode map that makes the text searchable.
    for (slot_i, type0, cid, desc, file, cmap_id) in &font_ids {
        let slot = &fonts.slots[*slot_i];
        let tag = format!("{}{}", ["VUPROA", "VUPROB", "VUPROC"][*slot_i % 3], "+");
        let base = format!("{tag}{}", slot.base);
        let base_name = Name(base.as_bytes());
        let scale = 1000.0 / slot.upem();
        pdf.type0_font(*type0)
            .base_font(base_name)
            .encoding_predefined(Name(b"Identity-H"))
            .descendant_font(*cid)
            .to_unicode(*cmap_id);
        let system = SystemInfo { registry: Str(b"Adobe"), ordering: Str(b"Identity"), supplement: 0 };
        let mut cidf = pdf.cid_font(*cid);
        cidf.subtype(CidFontType::Type2)
            .base_font(base_name)
            .system_info(system)
            .font_descriptor(*desc)
            .default_width(0.0);
        {
            let mut widths = cidf.widths();
            for (gid, adv) in &slot.widths {
                widths.consecutive(*gid, [*adv]);
            }
        }
        cidf.cid_to_gid_map_predefined(Name(b"Identity"));
        cidf.finish();
        let bbox = slot.face.global_bounding_box();
        pdf.font_descriptor(*desc)
            .name(base_name)
            .flags(FontFlags::NON_SYMBOLIC)
            .bbox(Rect::new(
                bbox.x_min as f32 * scale,
                bbox.y_min as f32 * scale,
                bbox.x_max as f32 * scale,
                bbox.y_max as f32 * scale,
            ))
            .italic_angle(0.0)
            .ascent(slot.face.ascender() as f32 * scale)
            .descent(slot.face.descender() as f32 * scale)
            .cap_height(slot.face.capital_height().unwrap_or(700) as f32 * scale)
            .stem_v(if *slot_i == BLD { 140.0 } else { 80.0 })
            .font_file2(*file);
        let subset = subsetter::subset(slot.data, 0, &slot.remap).unwrap_or_else(|_| slot.data.to_vec());
        pdf.stream(*file, &deflate(&subset)).filter(Filter::FlateDecode);
        let mut cmap = UnicodeCmap::new(Name(b"Custom"), system);
        for (gid, c) in &slot.chars {
            cmap.pair(*gid, *c);
        }
        pdf.cmap(*cmap_id, &cmap.finish());
    }

    pdf.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_receipt_is_one_page_with_only_the_letters_it_uses() {
        let d = Document {
            title: "Receipt".into(),
            number: "00012".into(),
            from: vec!["Vuuut".into(), "1 High Street".into()],
            to: vec!["Αλέξης Ñandú ৳".into(), "x".repeat(400)],
            details: vec![("Paid on".into(), "3 December 2026".into())],
            line: ("Creator plan, monthly".into(), "For halogen".into(), "€15".into()),
            sums: vec![("Subtotal".into(), "€15".into()), ("Tax".into(), "€3".into()), ("Total".into(), "€18".into())],
            notes: vec!["Paid. Nothing is owed.".into()],
        };
        let pdf = render(&d);
        assert!(pdf.starts_with(b"%PDF-") && pdf.ends_with(b"%%EOF"));
        assert!(pdf.len() < 80_000, "{} bytes", pdf.len());
    }
}
