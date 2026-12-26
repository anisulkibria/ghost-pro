//! Counting what every site uses, as it happens.
//!
//! The edge sees each request, so it counts them, in memory. Every fifteen
//! seconds the server and the sites' processes are looked at as well, and once
//! a minute all of it is written down in one go (`pro_db::metrics`). A visit
//! never waits for a database write.
use axum::body::Body;
use axum::http::{header, HeaderMap, Method, StatusCode};
use pro_db::metrics::{Server, Site};
use pro_supervisor::machine::{Look, Machine, Process};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::state::AppState;

/// How often the server is looked at.
const LOOK_EVERY: Duration = Duration::from_secs(15);
/// Looks per written minute.
const LOOKS: u32 = 4;
/// A site's “last visit” is written this often at most.
const TOUCH_EVERY: Duration = Duration::from_secs(20);

#[derive(Default)]
pub struct Metering {
    sites: Mutex<HashMap<String, Site>>,
    touched: Mutex<HashMap<String, Instant>>,
    now: Mutex<Option<Latest>>,
}

/// The last look at the server, for “now” on the screens.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Latest {
    pub server: Look,
    pub processes: Vec<Process>,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Metering {
    pub fn site(&self, tenant_id: &str, change: impl FnOnce(&mut Site)) {
        change(held(&self.sites).entry(tenant_id.to_string()).or_default());
    }

    /// Whether it is time to write down that this site had a visit. Once
    /// every few seconds is plenty: it decides when a site may sleep.
    pub fn should_touch(&self, tenant_id: &str) -> bool {
        let mut touched = held(&self.touched);
        if touched.get(tenant_id).is_some_and(|at| at.elapsed() < TOUCH_EVERY) {
            return false;
        }
        touched.insert(tenant_id.to_string(), Instant::now());
        true
    }

    pub fn now(&self) -> Option<Latest> {
        held(&self.now).clone()
    }

    fn take(&self) -> Vec<(String, Site)> {
        std::mem::take(&mut *held(&self.sites)).into_iter().collect()
    }

    /// Count the bytes that go through a body, when it is done with.
    pub fn counted(self: &Arc<Self>, tenant_id: &str, body: Body, out: bool) -> Body {
        Body::new(Counted { inner: body, bytes: 0, out, tenant_id: tenant_id.to_string(), to: self.clone() })
    }

    /// Write down everything counted so far. What could not be written is
    /// kept for the next time.
    pub async fn flush(&self, state: &AppState, server: Option<&Server>) {
        let sites = self.take();
        if let Err(e) = pro_db::metrics::record(&state.db, chrono::Utc::now(), &sites, server).await {
            tracing::warn!("could not write down what the sites used: {e}");
            for (id, figures) in &sites {
                self.site(id, |s| s.add(figures));
            }
        }
    }
}

struct Counted {
    inner: Body,
    bytes: i64,
    out: bool,
    tenant_id: String,
    to: Arc<Metering>,
}

impl http_body::Body for Counted {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(Some(Ok(frame))) = &polled {
            self.bytes += frame.data_ref().map_or(0, |d| d.len() as i64);
        }
        polled
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// Also when a visitor leaves halfway: what was sent was sent.
impl Drop for Counted {
    fn drop(&mut self) {
        if self.bytes > 0 {
            let (bytes, out) = (self.bytes, self.out);
            self.to.site(&self.tenant_id, |s| *(if out { &mut s.bytes_out } else { &mut s.bytes_in }) += bytes);
        }
    }
}

/// What about a request decides whether it was a person reading a page.
pub struct Asked {
    page: bool,
}

impl Asked {
    pub fn of(method: &Method, path: &str, headers: &HeaderMap) -> Self {
        let agent = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
        let robot = agent.is_empty() || ["bot", "crawl", "spider", "slurp", "curl/", "wget", "python", "monitor"].iter().any(|w| agent.contains(w));
        let staff = ["/vuuut", "/ghost"].iter().any(|a| path.strip_prefix(a).is_some_and(|r| r.is_empty() || r.starts_with(['/', '?'])));
        Self { page: method == Method::GET && !robot && !staff }
    }

    pub fn is_page(&self, status: StatusCode, headers: &HeaderMap) -> bool {
        self.page
            && status == StatusCode::OK
            && headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("text/html"))
    }
}

/// Add one look at the processes to what the sites used.
fn add_processes(to: &Metering, processes: &[Process], secs: i64) {
    for p in processes {
        to.site(&p.tenant_id, |s| {
            s.up_secs += secs;
            s.cpu_ms += p.cpu_ms as i64;
            s.memory_secs += p.memory as i64 * secs;
            s.memory_peak = s.memory_peak.max(p.memory as i64);
            s.files_peak = s.files_peak.max(p.files as i64);
        });
    }
}

fn reading(look: &Look, running: usize) -> Server {
    let cpu = (look.cpu * 100.0) as i64;
    Server {
        readings: 1,
        cpu_sum: cpu,
        cpu_peak: cpu,
        load_sum: (look.load * 100.0) as i64,
        memory_sum: look.memory_used as i64,
        memory_peak: look.memory_used as i64,
        memory_total: look.memory_total as i64,
        disk_used: look.disk_used as i64,
        disk_total: look.disk_total as i64,
        net_in: look.net_in as i64,
        net_out: look.net_out as i64,
        running_sum: running as i64,
        running_peak: running as i64,
    }
}

/// Look, add up, write down, for ever.
///
/// The edge sees the requests and the agent the processes. When they are two
/// programs each writes down its own half, which the database adds up.
pub async fn run(state: AppState) {
    let mut machine = Machine::new(&state.config.data_dir());
    let mut server = Server::default();
    let mut looks = 0;
    let mut minutes = 0;
    let mut last = Instant::now();
    let mut clock = tokio::time::interval(LOOK_EVERY);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        clock.tick().await;
        let (tools, logs) = (state.tools.clone(), state.config.log_dir());
        let _ = tokio::task::spawn_blocking(move || tools.visits.write(&logs)).await;
        if !state.role.has_the_sites() {
            looks += 1;
            if looks >= LOOKS {
                looks = 0;
                state.metering.flush(&state, None).await;
            }
            continue;
        }
        let running = state.supervisor.running();
        let count = running.len();
        // Reading the system's files is short, but it is not this thread's work.
        let Ok((back, seen)) = tokio::task::spawn_blocking(move || {
            let seen = machine.look(&running);
            (machine, seen)
        })
        .await
        else {
            tracing::error!("reading the server's use of itself stopped working");
            return;
        };
        machine = back;
        let secs = last.elapsed().as_secs_f64().round() as i64;
        last = Instant::now();
        for crash in state.supervisor.take_crashes() {
            state.metering.site(&crash.tenant_id, |s| s.crashes += 1);
            if crash.memory {
                state.tools.starved.note(&crash.tenant_id);
            }
        }
        if let Some((look, processes)) = seen {
            add_processes(&state.metering, &processes, secs);
            server.add(&reading(&look, count));
            *held(&state.metering.now) = Some(Latest { server: look, processes });
        }
        looks += 1;
        if looks >= LOOKS {
            looks = 0;
            let full = std::mem::take(&mut server);
            state.metering.flush(&state, (full.readings > 0).then_some(&full)).await;
            if minutes % 30 == 0 {
                let state = state.clone();
                tokio::spawn(async move { crate::resources::measure_disk(&state).await });
            }
            minutes += 1;
            if minutes % 5 == 0 {
                if let Err(e) = crate::alerts::check(&state).await {
                    tracing::error!("could not check for trouble: {e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(path: &str, agent: &str) -> bool {
        let mut h = HeaderMap::new();
        h.insert(header::USER_AGENT, agent.parse().unwrap());
        let mut answer = HeaderMap::new();
        answer.insert(header::CONTENT_TYPE, "text/html; charset=utf-8".parse().unwrap());
        Asked::of(&Method::GET, path, &h).is_page(StatusCode::OK, &answer)
    }

    #[test]
    fn a_page_is_a_person_reading_the_site() {
        let person = "Mozilla/5.0 (Macintosh) Safari/605";
        assert!(asked("/about/?ref=x", person));
        assert!(asked("/ghostwriting/", person));
        assert!(!asked("/vuuut/posts/", person));
        assert!(!asked("/ghost", person));
        assert!(!asked("/about/", "Mozilla/5.0 (compatible; Googlebot/2.1)"));
        assert!(!asked("/about/", ""));
    }

    #[tokio::test]
    async fn bytes_are_counted_even_when_nobody_reads_to_the_end() {
        let m = Arc::new(Metering::default());
        let body = m.counted("a", Body::from(vec![0u8; 5000]), true);
        assert_eq!(http_body::Body::size_hint(&body).exact(), Some(5000), "the length still goes out");
        axum::body::to_bytes(body, 10_000).await.unwrap();
        drop(m.counted("a", Body::from("unread"), false));
        let sites = m.take();
        assert_eq!((sites[0].1.bytes_out, sites[0].1.bytes_in), (5000, 0));
        assert!(m.should_touch("a") && !m.should_touch("a") && m.should_touch("b"));
    }
}
