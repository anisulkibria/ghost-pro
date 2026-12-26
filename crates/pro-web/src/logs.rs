//! A site's log and its visitor log.
//!
//! The site writes the first one itself. The second is written here at the
//! edge, one line per request, in batches every few seconds, so a visit never
//! waits for the disk. It holds paths without what comes after the `?`, as
//! that is where sign-in links and email addresses end up, and lines older
//! than thirty days are dropped.
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use pro_core::{ProError, Result, StaffRole, Tenant};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path as FilePath, PathBuf};
use std::sync::Mutex;

use crate::here::{Here, Side};
use crate::reply;
use crate::state::AppState;
use crate::view::{self, attr, esc};

/// Lines shown on the page. The download has all of them.
const SHOWN: usize = 300;
/// Lines waiting to be written. Past this the site is under an attack, and
/// memory matters more than a complete list of it.
const WAITING: usize = 50_000;
/// How long a visitor's address is kept.
const KEEP_DAYS: i64 = 30;

/// Visits that are not written down yet, and the turn to write.
#[derive(Default)]
pub struct Visits {
    waiting: Mutex<Vec<(String, String)>>,
    writing: Mutex<()>,
}

/// One request, as the edge saw it.
pub struct Visit<'a> {
    pub ip: Option<std::net::IpAddr>,
    pub method: &'a str,
    pub path: &'a str,
    pub agent: &'a str,
    pub status: u16,
    pub ms: i64,
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn clean(text: &str, most: usize) -> String {
    text.chars().take(most).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

impl Visits {
    pub fn note(&self, slug: &str, v: Visit<'_>) {
        let line = format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            pro_core::now_iso(),
            v.ip.map(|ip| ip.to_string()).unwrap_or_else(|| "-".into()),
            v.method,
            v.status,
            v.ms,
            clean(v.path, 300),
            clean(v.agent, 200),
        );
        let mut waiting = held(&self.waiting);
        if waiting.len() < WAITING {
            waiting.push((slug.to_string(), line));
        }
    }

    /// Write down what is waiting. Blocks, so not on a thread that serves.
    pub fn write(&self, dir: &FilePath) {
        let _turn = held(&self.writing);
        let mut by_site: HashMap<String, String> = HashMap::new();
        for (slug, line) in std::mem::take(&mut *held(&self.waiting)) {
            by_site.entry(slug).or_default().push_str(&line);
        }
        if by_site.is_empty() {
            return;
        }
        let _ = std::fs::create_dir_all(dir);
        for (slug, lines) in by_site {
            let path = dir.join(format!("{slug}.visits.log"));
            let done = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(lines.as_bytes()));
            if let Err(e) = done {
                tracing::warn!("could not write {}: {e}", path.display());
            }
        }
    }

    /// Drop the lines that are too old. Every file starts with its oldest.
    pub fn forget_old(&self, dir: &FilePath) {
        let _turn = held(&self.writing);
        let before = pro_core::days_from_now(-KEEP_DAYS);
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if !entry.file_name().to_string_lossy().contains(".visits.log") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
            if text.lines().next().is_none_or(|l| l >= before.as_str()) {
                continue;
            }
            let kept: String = text.split_inclusive('\n').skip_while(|l| *l < before.as_str()).collect();
            let _ = if kept.is_empty() { std::fs::remove_file(entry.path()) } else { std::fs::write(entry.path(), kept) };
        }
    }
}

/// Which of the two.
#[derive(Clone, Copy, PartialEq)]
enum Which {
    Site,
    Visits,
}

impl Which {
    fn of(query: &HashMap<String, String>) -> Self {
        if query.get("log").map(String::as_str) == Some("visits") { Which::Visits } else { Which::Site }
    }
    fn key(self) -> &'static str {
        match self {
            Which::Site => "site",
            Which::Visits => "visits",
        }
    }
    /// Its files, newest first.
    fn files(self, state: &AppState, slug: &str) -> Vec<PathBuf> {
        let name = match self {
            Which::Site => format!("{slug}.log"),
            Which::Visits => format!("{slug}.visits.log"),
        };
        let dir = state.config.log_dir();
        std::iter::once(dir.join(&name))
            .chain((1..=pro_supervisor::logs::KEEP).map(|n| dir.join(format!("{name}.{n}"))))
            .collect()
    }
}

/// Everything a site's log files are called, for taking them away with it.
pub async fn remove(state: &AppState, slug: &str) {
    for which in [Which::Site, Which::Visits] {
        for file in which.files(state, slug) {
            let _ = tokio::fs::remove_file(file).await;
        }
    }
}

/// Without the codes that colour it in a terminal.
fn without_colours(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// How serious a line of the site's log is.
fn level(line: &str) -> &'static str {
    // The time comes first and the level second.
    match line.split_whitespace().nth(1) {
        _ if line.contains("panicked at") => "error",
        Some("ERROR") => "error",
        Some("WARN") => "warn",
        _ => "info",
    }
}

fn wanted(which: Which, line: &str, show: &str) -> bool {
    match (which, show) {
        (_, "") => true,
        (Which::Site, "error") => level(line) == "error",
        (Which::Site, "warn") => level(line) != "info",
        (Which::Visits, "refused") => line.split('\t').nth(3).is_some_and(|s| s.starts_with('4')),
        (Which::Visits, "failed") => line.split('\t').nth(3).is_some_and(|s| s.starts_with('5')),
        (Which::Visits, "pages") => {
            let path = line.split('\t').nth(5).unwrap_or("");
            // A page has no extension; pictures and scripts have.
            !path.rsplit('/').next().unwrap_or("").contains('.') && line.split('\t').nth(2) == Some("GET")
        }
        _ => true,
    }
}

/// The newest lines that match, newest first.
fn read(files: &[PathBuf], which: Which, search: &str, show: &str) -> Vec<String> {
    let search = search.to_lowercase();
    let mut out = Vec::new();
    for file in files {
        let Ok(bytes) = std::fs::read(file) else { continue };
        for line in String::from_utf8_lossy(&bytes).lines().rev() {
            let line = without_colours(line);
            if line.trim().is_empty() || !wanted(which, &line, show) || !(search.is_empty() || line.to_lowercase().contains(&search)) {
                continue;
            }
            out.push(line);
            if out.len() >= SHOWN {
                return out;
            }
        }
    }
    out
}

/// The last errors a site wrote down, newest first and without repeats.
pub async fn recent_errors(state: &AppState, tenant: &Tenant, most: usize) -> Vec<String> {
    let files = Which::Site.files(state, &tenant.slug);
    let lines = tokio::task::spawn_blocking(move || read(&files, Which::Site, "", "error")).await.unwrap_or_default();
    let home = format!("{}/", state.config.tenant_dir(&tenant.id).display());
    let mut out: Vec<String> = Vec::new();
    for line in lines {
        // The same without its time.
        let what = line.split_once(' ').map_or(line.as_str(), |(_, rest)| rest).to_string();
        if !out.iter().any(|o| o.ends_with(&what)) {
            out.push(line.replace(&home, "").chars().take(400).collect());
        }
        if out.len() == most {
            break;
        }
    }
    out
}

pub async fn part(state: &AppState, tenant: &Tenant, base: &str, query: &HashMap<String, String>) -> Result<String> {
    let which = Which::of(query);
    let (search, show) = (query.get("q").map(|q| q.trim()).unwrap_or(""), query.get("show").map(String::as_str).unwrap_or(""));
    let live = query.contains_key("live");
    let (tools, dir, files) = (state.tools.clone(), state.config.log_dir(), which.files(state, &tenant.slug));
    let (s, f) = (search.to_string(), show.to_string());
    let lines = tokio::task::spawn_blocking(move || {
        tools.visits.write(&dir);
        read(&files, which, &s, &f)
    })
    .await
    .map_err(ProError::internal)?;

    // Where on the server a site lives is of no use to whoever reads this.
    let home = format!("{}/", state.config.tenant_dir(&tenant.id).display());
    let lines: Vec<String> = lines.into_iter().map(|l| l.replace(&home, "")).collect();

    let href = |live: bool| {
        format!("{base}/logs?log={}&q={}&show={}{}", which.key(), view::urlencode(search), view::urlencode(show), if live { "&live=1" } else { "" })
    };
    let mut out = String::new();
    if live {
        out.push_str(&format!(r#"<meta http-equiv="refresh" content="4;url={}">"#, attr(&href(true))));
    }
    out.push_str(&view::seg_bar(&[
        (format!("{base}/logs"), "Site log".into(), None, which == Which::Site),
        (format!("{base}/logs?log=visits"), "Visitors".into(), None, which == Which::Visits),
    ]));
    let choices: &[(&str, &str)] = match which {
        Which::Site => &[("", "Everything"), ("warn", "Warnings and errors"), ("error", "Errors only")],
        Which::Visits => &[("", "Everything"), ("pages", "Pages only"), ("refused", "Not found or refused"), ("failed", "Failed")],
    };
    let options: String = choices.iter().map(|(k, l)| format!(r#"<option value="{k}"{}>{l}</option>"#, view::flag("selected", *k == show))).collect();
    out.push_str(&format!(
        r#"<form method="get" action="{base}/logs" class="card log-bar"><input type="hidden" name="log" value="{log}">{search}{show}<button class="btn tonal" type="submit">Search</button>
<span class="log-do"><a class="btn text" href="{live_href}">{live_label}</a><a class="btn text" href="{base}/logs/download?log={log}">Download</a></span></form>"#,
        log = which.key(),
        search = view::field_full("q", if which == Which::Site { "Search the log" } else { "Search by path, address or browser" }, "search", search, None, ""),
        show = view::select("show", "Show", &options, None, false),
        live_href = attr(&href(!live)),
        live_label = if live { "Stop following" } else { "Follow live" },
    ));

    if lines.is_empty() {
        out.push_str(&if search.is_empty() && show.is_empty() {
            view::empty("Nothing in this log yet", match which {
                Which::Site => "The site writes here when it starts, and when something goes wrong.",
                Which::Visits => "Every visit is listed here within a few seconds.",
            }, None)
        } else {
            view::empty("No lines match", "Try another search, or show everything.", None)
        });
        return Ok(out);
    }
    out.push_str(&match which {
        Which::Site => {
            let body: String = lines.iter().map(|l| format!(r#"<span class="{}">{}</span>"#, level(l), esc(l))).collect::<Vec<_>>().join("\n");
            format!(r#"<div class="card"><pre class="log" tabindex="0" aria-label="Site log, newest first">{body}</pre></div>"#)
        }
        Which::Visits => {
            let rows: String = lines.iter().map(|l| visit_row(l)).collect();
            view::table(&["When", "Visitor", "Asked for", "Answer", "num:Time", "Browser"], &rows)
        }
    });
    out.push_str(&format!(
        r#"<p class="hint">Newest first{}.{} Times are UTC.</p>"#,
        if lines.len() == SHOWN { format!(", the last {SHOWN} that match") } else { String::new() },
        if which == Which::Visits { format!(" Kept for {KEEP_DAYS} days.") } else { String::new() },
    ));
    Ok(out)
}

fn visit_row(line: &str) -> String {
    let mut f = line.split('\t');
    let mut next = || f.next().unwrap_or("");
    let (at, ip, method, status, ms, path, agent) = (next(), next(), next(), next(), next(), next(), next());
    let kind = match status.as_bytes().first() {
        Some(b'2') | Some(b'3') => view::PillKind::Plain,
        Some(b'4') => view::PillKind::Warn,
        _ => view::PillKind::Bad,
    };
    format!(
        r#"<tr><td class="muted at">{}</td><td class="mono">{}</td><td class="wrap path"><span class="muted">{}</span> <span class="mono">{}</span></td><td>{}</td><td class="num">{} ms</td><td class="muted wrap">{}</td></tr>"#,
        esc(&at.replace('T', " ").replace('Z', "")),
        esc(ip),
        esc(method),
        esc(path),
        view::status_pill(status, kind),
        esc(ms),
        esc(&browser(agent)),
    )
}

/// “Safari on iPhone” from what a browser calls itself.
fn browser(agent: &str) -> String {
    if agent.trim().is_empty() {
        return "Did not say".into();
    }
    let lower = agent.to_lowercase();
    if let Some(bot) = agent.split(|c: char| !(c.is_alphanumeric() || c == '-')).find(|w| {
        let w = w.to_lowercase();
        w.len() > 3 && (w.ends_with("bot") || w.contains("crawler") || w.contains("spider"))
    }) {
        return format!("{bot} (robot)");
    }
    let name = [("edg/", "Edge"), ("opr/", "Opera"), ("firefox/", "Firefox"), ("chrome/", "Chrome"), ("crios/", "Chrome"), ("safari/", "Safari"), ("curl/", "curl")]
        .iter()
        .find(|(k, _)| lower.contains(k))
        .map(|(_, n)| *n);
    let on = [("iphone", "iPhone"), ("ipad", "iPad"), ("android", "Android"), ("windows", "Windows"), ("mac os", "Mac"), ("linux", "Linux")]
        .iter()
        .find(|(k, _)| lower.contains(k))
        .map(|(_, n)| *n);
    match (name, on) {
        (Some(n), Some(o)) => format!("{n} on {o}"),
        (Some(n), None) => n.into(),
        _ => agent.chars().take(60).collect(),
    }
}

/// `GET …/sites/{id}/logs/download?log=site|visits`: all of it, oldest first.
pub async fn download(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_redirect(&format!("{}/logs", side.site(&id)), &state.chrome(&headers), async {
        let here = Here::any(&state, &headers, side, &id, StaffRole::Support).await?;
        let which = Which::of(&query);
        let (tools, dir) = (state.tools.clone(), state.config.log_dir());
        let _ = tokio::task::spawn_blocking(move || tools.visits.write(&dir)).await;
        let mut all: std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>> = Box::pin(tokio::io::empty());
        for file in which.files(&state, &here.tenant.slug).into_iter().rev() {
            if let Ok(file) = tokio::fs::File::open(file).await {
                all = Box::pin(tokio::io::AsyncReadExt::chain(all, file));
            }
        }
        let mut answer = Response::new(axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(all)));
        let h = answer.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
        h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{}-{}.log\"", here.tenant.slug, which.key())) {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
        Ok(answer)
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visits_are_written_read_back_and_forgotten_in_time() {
        let dir = std::env::temp_dir().join(format!("pro-visits-{}", pro_core::ids::object_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("alice.visits.log");
        let old = pro_core::days_from_now(-40);
        std::fs::write(&file, format!("{old}\t1.1.1.1\tGET\t200\t5\t/old/\tx\n")).unwrap();
        let v = Visits::default();
        let visit = |path, status| Visit { ip: Some("203.0.113.7".parse().unwrap()), method: "GET", path, agent: "Mozilla/5.0 (iPhone) Safari/6\t", status, ms: 12 };
        v.note("alice", visit("/about/", 200));
        v.note("alice", visit("/x.css", 404));
        v.write(&dir);
        v.write(&dir);
        let all = read(&[file.clone()], Which::Visits, "", "");
        assert_eq!(all.len(), 3);
        assert!(all[0].contains("/x.css"), "newest first");
        assert_eq!(all[0].split('\t').count(), 7, "a tab in the browser's name does not add a column");
        assert_eq!(read(&[file.clone()], Which::Visits, "ABOUT", "").len(), 1);
        assert_eq!(read(&[file.clone()], Which::Visits, "", "refused").len(), 1);
        assert_eq!(read(&[file.clone()], Which::Visits, "", "pages").len(), 2);
        v.forget_old(&dir);
        let left = std::fs::read_to_string(&file).unwrap();
        assert!(left.contains("/about/") && !left.contains("/old/"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn colours_go_and_levels_stay() {
        let line = without_colours("\u{1b}[2m2026-12-25T15:14:43Z\u{1b}[0m \u{1b}[33m WARN\u{1b}[0m \u{1b}[2mvuuut\u{1b}[0m: slow");
        assert_eq!(line, "2026-12-25T15:14:43Z  WARN vuuut: slow");
        assert_eq!(level(&line), "warn");
        assert_eq!(level("2026-12-25T15:14:43Z  INFO vuuut: an ERROR page theme was found that is long"), "info");
        assert_eq!(browser("Mozilla/5.0 (compatible; Googlebot/2.1; +http://x)"), "Googlebot (robot)");
        assert_eq!(browser("Mozilla/5.0 (iPhone; CPU iPhone OS 18 like Mac OS X) Version/18 Safari/604.1"), "Safari on iPhone");
    }
}
