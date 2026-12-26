//! Charts, drawn here and sent as finished HTML.
//!
//! The panels run no script at all (see `reply`), so what a chart shows when
//! somebody points at it is already in the page, one hidden box per moment,
//! and the stylesheet shows the one under the pointer. Every figure is also
//! in the table below the charts ([`figures`]), for keyboards and copying.
use chrono::{DateTime, Duration, Timelike, Utc};
use pro_db::metrics::{Grain, Span};
use std::collections::HashMap;

use crate::view::{self, attr, esc};

// ---------------------------------------------------------------------------
// The stretch of time
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Day,
    Yesterday,
    Week,
    Month,
    Quarter,
    /// The last twelve months, for money. Not offered with the others.
    Year,
}

impl Range {
    pub const ALL: [Range; 5] = [Range::Day, Range::Yesterday, Range::Week, Range::Month, Range::Quarter];

    pub fn key(self) -> &'static str {
        match self {
            Range::Day => "24h",
            Range::Yesterday => "yesterday",
            Range::Week => "7d",
            Range::Month => "30d",
            Range::Quarter => "90d",
            Range::Year => "12m",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Range::Day => "Last 24 hours",
            Range::Yesterday => "Yesterday",
            Range::Week => "7 days",
            Range::Month => "30 days",
            Range::Quarter => "90 days",
            Range::Year => "12 months",
        }
    }
    pub fn from_query(query: &HashMap<String, String>) -> Self {
        let asked = query.get("range").map(String::as_str).unwrap_or("");
        Self::ALL.into_iter().find(|r| r.key() == asked).unwrap_or(Range::Day)
    }

    fn grain(self) -> Grain {
        match self {
            Range::Day => Grain::Minute,
            Range::Yesterday | Range::Week => Grain::Hour,
            Range::Month | Range::Quarter | Range::Year => Grain::Day,
        }
    }
    /// How long one point of a chart is.
    pub fn step(self) -> Duration {
        match self {
            Range::Day => Duration::minutes(15),
            Range::Yesterday => Duration::hours(1),
            Range::Week => Duration::hours(3),
            Range::Month | Range::Quarter => Duration::days(1),
            Range::Year => Duration::days(30),
        }
    }
    /// One point in words, for “requests per …”.
    pub fn step_label(self) -> &'static str {
        match self {
            Range::Day => "15 minutes",
            Range::Yesterday => "hour",
            Range::Week => "3 hours",
            Range::Month | Range::Quarter => "day",
            Range::Year => "month",
        }
    }

    pub fn span(self, now: DateTime<Utc>) -> Span {
        let step = self.step().num_seconds();
        let floor = |t: DateTime<Utc>, by: i64| DateTime::from_timestamp(t.timestamp() - t.timestamp().rem_euclid(by), 0).unwrap_or(t);
        let day = 86_400;
        let (from, to) = match self {
            Range::Day => (floor(now, step) + self.step() - Duration::days(1), now),
            Range::Yesterday => (floor(now, day) - Duration::days(1), floor(now, day)),
            Range::Week => (floor(now, step) + self.step() - Duration::days(7), now),
            Range::Month => (floor(now, day) - Duration::days(29), now),
            Range::Quarter => (floor(now, day) - Duration::days(89), now),
            Range::Year => (floor(now, day) - Duration::days(364), now),
        };
        Span { grain: self.grain(), from, to }
    }

    /// Put readings into the points of a chart. A point with none stays empty.
    pub fn points<T: Default + Clone>(self, span: &Span, rows: &[(String, T)], add: impl Fn(&mut T, &T)) -> Vec<Point<T>> {
        let step = self.step();
        let n = ((span.to - span.from).num_seconds() as f64 / step.num_seconds() as f64).ceil().max(1.0) as usize;
        let mut points: Vec<Point<T>> = (0..n)
            .map(|i| {
                let at = span.from + step * i as i32;
                Point { at, secs: (span.to.min(at + step) - at).num_seconds().max(1), sum: T::default(), any: false }
            })
            .collect();
        for (at, row) in rows {
            let Some(at) = pro_core::parse_iso(at) else { continue };
            let i = (at - span.from).num_seconds().div_euclid(step.num_seconds());
            if let Some(p) = usize::try_from(i).ok().and_then(|i| points.get_mut(i)) {
                add(&mut p.sum, row);
                p.any = true;
            }
        }
        points
    }

    fn name(self, at: DateTime<Utc>) -> String {
        match self {
            Range::Day | Range::Yesterday => at.format("%H:%M").to_string(),
            Range::Week => at.format("%a %-d %b, %H:%M").to_string(),
            Range::Month | Range::Quarter => at.format("%-d %b").to_string(),
            Range::Year => at.format("%B %Y").to_string(),
        }
    }
    fn tick(self, at: DateTime<Utc>) -> String {
        match self {
            Range::Week => at.format("%a %-d").to_string(),
            Range::Year => at.format("%b").to_string(),
            _ => self.name(at),
        }
    }
    /// Whether the time under a chart is worth writing here: at hours and
    /// days people think in, not at whatever the first point happens to be.
    fn marks(self, at: DateTime<Utc>, i: usize) -> bool {
        let (hour, minute) = (at.hour(), at.minute());
        match self {
            Range::Day => minute == 0 && hour % 4 == 0,
            Range::Yesterday => hour % 4 == 0,
            Range::Week => hour < 3,
            Range::Month => i % 5 == 0,
            Range::Quarter => i % 15 == 0,
            Range::Year => true,
        }
    }

    pub fn bar(self, base: &str, keep: &str) -> String {
        view::seg_bar(
            &Self::ALL
                .iter()
                .map(|r| (format!("{base}?range={}{keep}", r.key()), r.label().to_string(), None, *r == self))
                .collect::<Vec<_>>(),
        )
    }
}

/// The first of each of the last twelve months, this one last.
pub fn months(now: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    use chrono::{Datelike, TimeZone};
    let this = now.year() * 12 + now.month0() as i32;
    (this - 11..=this).filter_map(|m| Utc.with_ymd_and_hms(m.div_euclid(12), m.rem_euclid(12) as u32 + 1, 1, 0, 0, 0).single()).collect()
}

#[derive(Debug, Clone)]
pub struct Point<T> {
    pub at: DateTime<Utc>,
    /// How much of it has passed, for the one that is still going on.
    pub secs: i64,
    pub sum: T,
    pub any: bool,
}

// ---------------------------------------------------------------------------
// One chart
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Unit {
    Count,
    Bytes,
    Percent,
    Millis,
    /// With the sign that goes in front of it.
    Money(&'static str),
}

impl Unit {
    pub fn show(self, v: f64) -> String {
        match self {
            Unit::Count => view::number(v.round() as i64),
            Unit::Bytes => pro_core::plans::bytes_display(v.round() as i64),
            Unit::Percent if v > 0.0 && v < 1.0 => format!("{}%", (v * 1000.0).round() / 1000.0),
            Unit::Percent if v.fract() < 1e-9 => format!("{v:.0}%"),
            Unit::Percent if v < 10.0 => format!("{v:.1}%"),
            Unit::Percent => format!("{v:.0}%"),
            Unit::Millis if v >= 10_000.0 => format!("{:.0} s", v / 1000.0),
            Unit::Millis if v >= 1_000.0 => format!("{:.1} s", v / 1000.0),
            Unit::Millis => format!("{v:.0} ms"),
            Unit::Money(sign) if v.fract().abs() < 1e-9 => format!("{sign}{}", view::number(v as i64)),
            Unit::Money(sign) => format!("{sign}{v:.2}"),
        }
    }

    /// A round top for the scale, and how many steps to it.
    fn scale(self, most: f64) -> (f64, usize) {
        let most = if most <= 0.0 { if self == Unit::Bytes { 1024.0 } else { 1.0 } } else { most };
        let thousand: f64 = if self == Unit::Bytes { 1024.0 } else { 1000.0 };
        // Below one, tenths: a sleepy site uses a fraction of a percent.
        let base = if most < 1.0 { 10f64.powf(most.log10().floor()) } else { thousand.powi((most.ln() / thousand.ln() + 1e-9).floor() as i32) };
        for (top, steps) in [(1.0, 2), (2.0, 2), (3.0, 3), (4.0, 4), (5.0, 5), (6.0, 3), (8.0, 4), (10.0, 5), (15.0, 3), (20.0, 4), (30.0, 3),
            (40.0, 4), (50.0, 5), (60.0, 3), (80.0, 4), (100.0, 4), (150.0, 3), (200.0, 4), (300.0, 3), (400.0, 4), (500.0, 5), (600.0, 3), (800.0, 4), (1024.0, 4)]
        {
            let top = if top == 1024.0 { thousand } else { top };
            if most <= base * top * 1.0001 {
                // Halves of one request, or of one percent, are not worth a line.
                let steps = if self == Unit::Count && base * top < steps as f64 { (base * top) as usize } else { steps };
                return (base * top, steps.max(1));
            }
        }
        (most, 4)
    }
}

pub struct Series {
    pub name: &'static str,
    pub values: Vec<Option<f64>>,
}

pub struct Chart<'a> {
    pub title: &'a str,
    /// The figure for the whole stretch, beside the title.
    pub total: String,
    pub unit: Unit,
    /// Amounts in a point are columns, levels are a line.
    pub columns: bool,
    pub series: Vec<Series>,
    /// The scale goes at least this far, and a dashed line says what it is.
    pub limit: Option<(f64, String)>,
}

impl Chart<'_> {
    pub fn draw<T>(&self, range: Range, points: &[Point<T>]) -> String {
        let n = points.len().max(1) as f64;
        let most = self.series.iter().flat_map(|s| s.values.iter().flatten()).copied().fold(0.0, f64::max);
        let (top, steps) = self.unit.scale(most.max(self.limit.as_ref().map_or(0.0, |l| l.0)));
        let y = |v: f64| 100.0 - (v / top * 100.0).clamp(0.0, 100.0);

        let mut plot = String::new();
        for i in 0..=steps {
            let v = top * i as f64 / steps as f64;
            plot.push_str(&format!(r#"<span class="line" style="top:{:.2}%"><i>{}</i></span>"#, y(v), esc(&self.unit.show(v))));
        }
        if !self.columns {
            let mut svg = String::new();
            for (k, s) in self.series.iter().enumerate() {
                let (line, area) = path(&s.values, &y);
                if self.series.len() == 1 {
                    svg.push_str(&format!(r#"<path class="fill s{}" d="{area}"/>"#, k + 1));
                }
                svg.push_str(&format!(r#"<path class="stroke s{}" d="{line}"/>"#, k + 1));
            }
            plot.push_str(&format!(r#"<svg viewBox="0 0 {n} 100" preserveAspectRatio="none" aria-hidden="true">{svg}</svg>"#));
        }
        if let Some((v, name)) = &self.limit {
            plot.push_str(&format!(r#"<span class="limit" style="top:{:.2}%"><i>{}</i></span>"#, y(*v), esc(name)));
        }
        plot.push_str(r#"<div class="hits">"#);
        for (i, p) in points.iter().enumerate() {
            let side = if i as f64 > n / 2.0 { " left" } else { "" };
            let mut inner = String::new();
            let mut said = String::new();
            for (k, s) in self.series.iter().enumerate() {
                let v = s.values.get(i).copied().flatten();
                if let (Some(v), true) = (v, self.columns) {
                    if v > 0.0 {
                        inner.push_str(&format!(r#"<b class="s{}" style="height:{:.2}%"></b>"#, k + 1, (100.0 - y(v)).max(0.8)));
                    }
                }
                if let (Some(v), false) = (v, self.columns) {
                    inner.push_str(&format!(r#"<u class="s{}" style="top:{:.2}%"></u>"#, k + 1, y(v)));
                }
                said.push_str(&format!(
                    "<span>{key}<strong>{value}</strong>{name}</span>",
                    key = if self.series.len() > 1 { format!(r#"<em class="s{}"></em>"#, k + 1) } else { String::new() },
                    value = v.map(|v| esc(&self.unit.show(v))).unwrap_or_else(|| "no reading".into()),
                    name = if self.series.len() > 1 { format!(" {}", esc(s.name)) } else { String::new() },
                ));
            }
            plot.push_str(&format!(r#"<div>{inner}<span class="tip{side}">{said}<small>{}</small></span></div>"#, esc(&range.name(p.at))));
        }
        plot.push_str("</div>");

        let ticks: String = points
            .iter()
            .enumerate()
            .filter(|(i, p)| range.marks(p.at, *i) && *i as f64 <= n * 0.94)
            .map(|(i, p)| format!(r#"<span style="left:{:.2}%">{}</span>"#, i as f64 / n * 100.0, esc(&range.tick(p.at))))
            .collect();
        let legend: String = if self.series.len() > 1 {
            let keys: String = self.series.iter().enumerate().map(|(k, s)| format!(r#"<span><em class="s{}"></em>{}</span>"#, k + 1, esc(s.name))).collect();
            format!(r#"<div class="legend">{keys}</div>"#)
        } else {
            String::new()
        };
        format!(
            r#"<figure class="chart card padded"><figcaption><span class="t">{title}</span><span class="v">{total}</span></figcaption>{legend}
<div class="plot" role="img" aria-label="{title}, {total}">{plot}</div><div class="ticks">{ticks}</div></figure>"#,
            title = attr(self.title),
            total = attr(&self.total),
        )
    }
}

/// The line, broken where there is no reading, and the area under it.
fn path(values: &[Option<f64>], y: &impl Fn(f64) -> f64) -> (String, String) {
    let (mut line, mut area) = (String::new(), String::new());
    let mut i = 0;
    while i < values.len() {
        let Some(_) = values[i] else {
            i += 1;
            continue;
        };
        let start = i;
        let mut piece = String::new();
        while let Some(v) = values.get(i).copied().flatten() {
            piece.push_str(&format!("{}{:.2} {:.2}", if i == start { "M" } else { "L" }, i as f64 + 0.5, y(v)));
            i += 1;
        }
        if i - start == 1 {
            // One reading alone would be a line of no length.
            let at = y(values[start].unwrap_or(0.0));
            piece = format!("M{:.2} {at:.2}L{:.2} {at:.2}", start as f64 + 0.2, start as f64 + 0.8);
            area.push_str(&format!("{piece}V100H{:.2}Z", start as f64 + 0.2));
            line.push_str(&piece);
            continue;
        }
        area.push_str(&format!("{piece}L{:.2} 100L{:.2} 100Z", i as f64 - 0.5, start as f64 + 0.5));
        line.push_str(&piece);
    }
    (line, area)
}

/// Every figure of the charts above, as a table that stays closed until asked.
pub fn figures<T>(range: Range, points: &[Point<T>], columns: &[(&str, &dyn Fn(&Point<T>) -> String)]) -> String {
    let heads: Vec<String> = std::iter::once("Time (UTC)".to_string()).chain(columns.iter().map(|(h, _)| format!("num:{h}"))).collect();
    let rows: String = points
        .iter()
        .rev()
        .map(|p| {
            let cells: String = columns.iter().map(|(_, f)| format!(r#"<td class="num">{}</td>"#, if p.any { esc(&f(p)) } else { "—".into() })).collect();
            format!("<tr><td>{}</td>{cells}</tr>", esc(&range.name(p.at)))
        })
        .collect();
    let heads: Vec<&str> = heads.iter().map(String::as_str).collect();
    format!(r#"<details class="figures"><summary>All figures as a table</summary>{}</details>"#, view::table(&heads, &rows))
}

/// One bar split into parts, each named below it with its size.
///
/// `rest` is what is left of the whole, drawn empty.
pub fn split(parts: &[(&str, i64)], rest: Option<(&str, i64)>) -> String {
    let whole = (parts.iter().map(|p| p.1).sum::<i64>() + rest.map_or(0, |r| r.1)).max(1) as f64;
    let shown = |n: i64| pro_core::plans::bytes_display(n);
    let mut bar = String::new();
    let mut names = String::new();
    // Colours belong to the part, not to its size, so they are given out
    // before the empty ones are left away.
    for (i, (name, bytes)) in parts.iter().enumerate().filter(|(_, p)| p.1 > 0) {
        let class = if i < 6 { format!("s{}", i + 1) } else { "none".into() };
        bar.push_str(&format!(r#"<span class="{class}" style="flex-grow:{:.4}" title="{}: {}"></span>"#, *bytes as f64 / whole * 100.0, attr(name), attr(&shown(*bytes))));
        names.push_str(&format!(r#"<span><em class="{class}"></em>{} <strong>{}</strong></span>"#, esc(name), esc(&shown(*bytes))));
    }
    if let Some((name, bytes)) = rest.filter(|r| r.1 > 0) {
        bar.push_str(&format!(r#"<span class="free" style="flex-grow:{:.4}" title="{}: {}"></span>"#, bytes as f64 / whole * 100.0, attr(name), attr(&shown(bytes))));
        names.push_str(&format!(r#"<span><em class="free"></em>{} <strong>{}</strong></span>"#, esc(name), esc(&shown(bytes))));
    }
    format!(r#"<div class="split"><div class="whole">{bar}</div><div class="legend">{names}</div></div>"#)
}

pub const STYLE: &str = r#"
/* ---- charts ---- */
.charts { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 12px; margin-bottom: 12px; }
.chart { margin: 0; overflow: visible; min-width: 0; }
.shell .chart.card { margin: 0; }
.shell .chart:hover { position: relative; z-index: 4; }
.chart figcaption { display: flex; justify-content: space-between; align-items: baseline; gap: 12px; margin-bottom: 14px; }
.chart .t { font-weight: 600; font-size: 14.5px; }
.chart .v { font-size: 13px; color: var(--on-surface-variant); text-align: right; }
.plot { position: relative; height: 150px; margin-left: 52px; }
.plot .line { position: absolute; left: 0; right: 0; height: 1px; background: var(--grid); }
.plot .line i, .plot .limit i { position: absolute; font-style: normal; font-size: 11px; line-height: 1; color: var(--on-surface-variant); white-space: nowrap; }
.plot .line i { right: calc(100% + 8px); top: -5px; font-variant-numeric: tabular-nums; }
.plot .limit { position: absolute; left: 0; right: 0; border-top: 1.5px dashed var(--on-surface-variant); }
.plot .limit i { right: 0; bottom: 4px; }
.plot svg { position: absolute; inset: 0; width: 100%; height: 100%; overflow: visible; }
.plot .stroke { fill: none; stroke: var(--c); stroke-width: 2px; stroke-linejoin: round; stroke-linecap: round; vector-effect: non-scaling-stroke; }
.plot .fill { fill: var(--c); opacity: .1; }
.plot .hits { position: absolute; inset: 0; display: flex; align-items: stretch; }
.plot .hits > div { position: relative; flex: 1 1 0; min-width: 0; display: flex; align-items: flex-end; justify-content: center; }
.plot .hits b { display: block; width: calc(100% - 2px); max-width: 24px; background: var(--c); border-radius: 4px 4px 0 0; }
.plot .hits u { display: none; position: absolute; left: 50%; width: 10px; height: 10px; margin: -5px 0 0 -5px; border-radius: 50%;
  background: var(--c); box-shadow: 0 0 0 2px var(--field-surface); z-index: 1; }
.plot .hits > div:hover { background: color-mix(in srgb, var(--on-surface) 7%, transparent); }
.plot .hits > div:hover u { display: block; }
.plot .tip { display: none; position: absolute; left: calc(100% + 8px); top: 0; z-index: 5; padding: 8px 12px; border-radius: 12px;
  background: var(--inverse-surface); color: var(--inverse-on-surface); font-size: 12.5px; white-space: nowrap; pointer-events: none; box-shadow: var(--shadow-2); }
.plot .tip.left { left: auto; right: calc(100% + 8px); }
.plot .tip span, .plot .tip small { display: block; }
.plot .tip small { opacity: .75; }
.plot .tip em, .legend em { display: inline-block; vertical-align: middle; background: var(--c); }
.plot .tip em { width: 12px; height: 3px; border-radius: 2px; margin-right: 6px; }
.plot .hits > div:hover .tip { display: block; }
.ticks { position: relative; height: 16px; margin: 6px 0 0 52px; font-size: 11px; color: var(--on-surface-variant); }
.ticks span { position: absolute; white-space: nowrap; }
.legend { display: flex; flex-wrap: wrap; gap: 6px 18px; font-size: 13px; color: var(--on-surface-variant); }
.chart .legend { margin: -6px 0 14px; }
.legend em { width: 10px; height: 10px; border-radius: 3px; margin-right: 7px; margin-top: -2px; }
.legend strong { color: var(--on-surface); font-weight: 600; }
.split .whole { display: flex; gap: 2px; height: 22px; margin-bottom: 14px; }
.split .whole span { flex: 0 1 0; min-width: 3px; background: var(--c); }
.split .whole span:first-child { border-radius: 6px 0 0 6px; }
.split .whole span:last-child { border-radius: 0 6px 6px 0; }
.split .whole span:only-child { border-radius: 6px; }
.split .none { --c: color-mix(in srgb, var(--on-surface) 34%, transparent); }
.split .whole .free, .legend em.free { background: color-mix(in srgb, var(--on-surface) 9%, transparent); }
.s1 { --c: var(--viz-1); } .s2 { --c: var(--viz-2); } .s3 { --c: var(--viz-3); }
.s4 { --c: var(--viz-4); } .s5 { --c: var(--viz-5); } .s6 { --c: var(--viz-6); }
.figures { margin: 4px 0 16px; }
.figures summary { cursor: pointer; font-size: 13.5px; font-weight: 500; color: var(--on-surface-variant); padding: 6px 4px; }
.figures .tbl-wrap { max-height: 420px; overflow: auto; }
.site-name { margin: 0; font-size: 18px; }
.site-use > .sub { margin: 2px 0 14px; color: var(--on-surface-variant); font-size: 13.5px; }
.site-use .tiles { margin: 0; }
.site-use .banner { margin: 12px 0 0; }
.stack > * + * { margin-top: 18px; }
td.at { white-space: nowrap; }
.site-name a { text-decoration: none; }
.saved { display: inline-flex; align-items: center; }
.seg-bar:has(> .saved) { align-items: center; }
.pager { display: flex; align-items: center; justify-content: center; gap: 14px; margin: 14px 0; font-size: 13.5px; }
.note { margin: 0 0 4px; font-size: 14.5px; overflow-wrap: anywhere; }
@media (max-width: 919px) { .charts { grid-template-columns: minmax(0, 1fr); } }
@media (forced-colors: active) { .plot .hits b, .split .whole span, .legend em { forced-color-adjust: none; } }
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_end_on_round_numbers() {
        assert_eq!(Unit::Count.scale(7.0), (8.0, 4));
        assert_eq!(Unit::Count.scale(1.0), (1.0, 1));
        assert_eq!(Unit::Count.scale(1_234.0), (2_000.0, 2));
        assert_eq!(Unit::Count.scale(0.0), (1.0, 1));
        assert_eq!(Unit::Bytes.scale(1024.0 * 1024.0 * 900.0).0, 1024f64.powi(3));
        assert_eq!(Unit::Percent.scale(100.0), (100.0, 4));
        assert_eq!((Unit::Percent.show(0.05), Unit::Percent.show(5.0), Unit::Percent.show(2.5)), ("0.05%".into(), "5%".into(), "2.5%".into()));
        assert!((Unit::Percent.scale(0.3).0 - 0.3).abs() < 1e-9);
    }

    #[test]
    fn readings_land_in_their_point() {
        let now = pro_core::parse_iso("2026-12-26T10:07:00Z").unwrap();
        for range in Range::ALL {
            let span = range.span(now);
            let at = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
            let rows = vec![(at(span.from), 1i64), (at(span.to - Duration::seconds(1)), 5), (at(span.from - Duration::days(2)), 100)];
            let points = range.points(&span, &rows, |a, b| *a += b);
            let n = points.len();
            assert_eq!(n, match range { Range::Day => 96, Range::Yesterday => 24, Range::Week => 56, Range::Year => 365, Range::Month => 30, Range::Quarter => 90 }, "{range:?}");
            assert_eq!((points[0].sum, points[n - 1].sum), (1, 5), "{range:?}");
            assert_eq!(points.iter().filter(|p| p.any).count(), 2);
        }
        assert_eq!(Range::Day.points(&Range::Day.span(now), &[] as &[(String, i64)], |a, b| *a += b).last().unwrap().secs, 7 * 60);
    }

    #[test]
    fn a_line_breaks_where_nothing_was_read() {
        let (line, area) = path(&[Some(1.0), Some(2.0), None, Some(3.0)], &|v| v);
        assert_eq!(line, "M0.50 1.00L1.50 2.00M3.20 3.00L3.80 3.00");
        assert_eq!(area.matches('Z').count(), 2);
    }
}
