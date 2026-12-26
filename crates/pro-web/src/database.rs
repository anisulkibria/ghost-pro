//! Looking into a site's database, for the owner only.
//!
//! To look, not to touch: the file is opened read-only, or the MySQL session
//! is, there is nowhere to type SQL, and passwords and keys are not shown. It
//! is opened for half an hour at a time by pressing a button, and each time is
//! in the site's activity, as the people in there are the customer's.
//!
//! Queries are sent as plain text without bound values, so that every column
//! type arrives as the text a person would read. What goes into them is
//! therefore either a name checked against the database's own list or a number,
//! and what somebody searched for goes in as hexadecimal.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{ProError, Result, StaffRole, Tenant};
use serde_json::json;
use sqlx::mysql::{MySqlConnectOptions, MySqlConnection};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{ConnectOptions, Connection, Executor, Row, ValueRef};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::here::{Here, Side};
use crate::owner_site::Part;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash};

const OPEN_FOR: Duration = Duration::from_secs(30 * 60);
const PER_PAGE: i64 = 50;

/// Who opened which site's database, and when.
#[derive(Default)]
pub struct Passes(Mutex<HashMap<(String, String), Instant>>);

impl Passes {
    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), Instant>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn give(&self, who: &str, tenant: &str) {
        let mut all = self.held();
        all.retain(|_, at| at.elapsed() < OPEN_FOR);
        all.insert((who.into(), tenant.into()), Instant::now());
    }
    pub fn take(&self, who: &str, tenant: &str) {
        self.held().remove(&(who.to_string(), tenant.to_string()));
    }
    pub fn has(&self, who: &str, tenant: &str) -> bool {
        self.held().get(&(who.to_string(), tenant.to_string())).is_some_and(|at| at.elapsed() < OPEN_FOR)
    }
}

enum Db {
    Sqlite(SqliteConnection),
    MySql(MySqlConnection),
}

type Cells = Vec<Option<String>>;

macro_rules! cells {
    ($rows:expr) => {
        $rows
            .iter()
            .map(|row| {
                (0..row.len())
                    .map(|i| {
                        if row.try_get_raw(i).map_err(told)?.is_null() {
                            return Ok(None);
                        }
                        let bytes: Vec<u8> = row.try_get_unchecked(i).map_err(told)?;
                        Ok(Some(match String::from_utf8(bytes) {
                            Ok(text) => text,
                            Err(e) => format!("({} bytes)", e.as_bytes().len()),
                        }))
                    })
                    .collect::<Result<Cells>>()
            })
            .collect::<Result<Vec<Cells>>>()
    };
}

/// The owner is told what the database said: they are the one to fix it.
fn told(e: sqlx::Error) -> ProError {
    ProError::BadRequest(format!("The database answered: {e}"))
}

impl Db {
    async fn open(state: &AppState, tenant: &Tenant) -> Result<Db> {
        let dir = state.config.tenant_dir(&tenant.id);
        let config = pro_provision::config_file::read(&dir, &state.config.tenants.env).await?;
        let c = &config["database"]["connection"];
        if config["database"]["client"] == "mysql" {
            let text = |k: &str| c[k].as_str().unwrap_or("").to_string();
            let mut o = MySqlConnectOptions::new()
                .host(&text("host"))
                .port(c["port"].as_u64().unwrap_or(3306) as u16)
                .username(&text("user"))
                .database(&text("database"));
            if !text("password").is_empty() {
                o = o.password(&text("password"));
            }
            let mut conn = o.connect().await.map_err(told)?;
            conn.execute("SET SESSION TRANSACTION READ ONLY").await.map_err(told)?;
            return Ok(Db::MySql(conn));
        }
        let file = dir.join(c["filename"].as_str().unwrap_or(pro_provision::backup::db_path(&dir)));
        if !file.is_file() {
            return Err(ProError::NotFound("This site has no database file.".into()));
        }
        let mut conn = SqliteConnectOptions::new().filename(&file).read_only(true).busy_timeout(Duration::from_secs(5)).connect().await.map_err(told)?;
        conn.execute("PRAGMA query_only = 1").await.map_err(told)?;
        Ok(Db::Sqlite(conn))
    }

    async fn ask(&mut self, sql: &str) -> Result<Vec<Cells>> {
        let work = async {
            match self {
                Db::Sqlite(c) => cells!(c.fetch_all(sql).await.map_err(told)?),
                Db::MySql(c) => cells!(c.fetch_all(sql).await.map_err(told)?),
            }
        };
        tokio::time::timeout(Duration::from_secs(20), work).await.map_err(|_| ProError::Unavailable("That took longer than 20 seconds, so it was stopped.".into()))?
    }

    async fn close(self) {
        let _ = match self {
            Db::Sqlite(c) => c.close().await,
            Db::MySql(c) => c.close().await,
        };
    }

    fn name(&self, name: &str) -> String {
        match self {
            Db::Sqlite(_) => format!("\"{}\"", name.replace('"', "\"\"")),
            Db::MySql(_) => format!("`{}`", name.replace('`', "``")),
        }
    }

    /// Whether a column has a text in it, whatever its type and case.
    fn contains(&self, column: &str, text: &str) -> String {
        let hex: String = text.bytes().map(|b| format!("{b:02x}")).collect();
        let column = self.name(column);
        match self {
            Db::Sqlite(_) => format!("instr(lower(CAST({column} AS TEXT)), lower(CAST(x'{hex}' AS TEXT))) > 0"),
            Db::MySql(_) => format!("LOCATE(LOWER(CONVERT(x'{hex}' USING utf8mb4)), LOWER(CAST({column} AS CHAR))) > 0"),
        }
    }

    async fn tables(&mut self) -> Result<Vec<String>> {
        let sql = match self {
            Db::Sqlite(_) => "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            Db::MySql(_) => "SELECT table_name FROM information_schema.tables WHERE table_schema = DATABASE() AND table_type = 'BASE TABLE' ORDER BY table_name",
        };
        Ok(self.ask(sql).await?.into_iter().filter_map(|r| r.into_iter().next().flatten()).collect())
    }

    /// `(name, type)` of each column.
    async fn columns(&mut self, table: &str) -> Result<Vec<(String, String)>> {
        let (sql, name, kind) = match self {
            Db::Sqlite(_) => (format!("PRAGMA table_info({})", self.name(table)), 1, 2),
            Db::MySql(_) => (format!("SHOW COLUMNS FROM {}", self.name(table)), 0, 1),
        };
        Ok(self
            .ask(&sql)
            .await?
            .into_iter()
            .filter_map(|r| Some((r.get(name)?.clone()?, r.get(kind)?.clone().unwrap_or_default())))
            .collect())
    }

    async fn counts(&mut self, tables: &[String]) -> Result<HashMap<String, i64>> {
        let mut out = HashMap::new();
        // One question for a hundred tables at a time.
        for some in tables.chunks(100) {
            let sql = some.iter().enumerate().map(|(n, t)| format!("SELECT {n}, COUNT(*) FROM {}", self.name(t))).collect::<Vec<_>>().join(" UNION ALL ");
            for row in self.ask(&sql).await? {
                let number = |i: usize| row.get(i).and_then(|c| c.as_deref()).and_then(|t| t.parse::<i64>().ok());
                if let (Some(n), Some(count)) = (number(0), number(1)) {
                    out.insert(some[n as usize].clone(), count);
                }
            }
        }
        Ok(out)
    }
}

const PRIVATE: [&str; 8] = ["password", "secret", "token", "hash", "private", "api_key", "credential", "session_data"];

/// Whether a column holds something nobody needs to see to help.
fn is_private(name: &str) -> bool {
    let name = name.to_lowercase();
    PRIVATE.iter().any(|p| name.contains(p))
}

/// A stored document with a password or a key somewhere in it, such as the
/// settings of a mail server.
fn holds_private(text: &str) -> bool {
    fn within(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::Object(o) => o.iter().any(|(k, v)| (is_private(k) && !matches!(v.as_str(), Some("") | None)) || within(v)),
            serde_json::Value::Array(a) => a.iter().any(within),
            _ => false,
        }
    }
    text.starts_with(['{', '[']) && serde_json::from_str(text).is_ok_and(|v| within(&v))
}

/// A row as it is shown. In a table of settings, the name of the setting says
/// whether its value is private.
fn shown(columns: &[(String, String)], row: Cells) -> Cells {
    let setting = columns.iter().position(|(c, _)| c == "key").and_then(|i| row.get(i).cloned().flatten()).unwrap_or_default();
    let hide_value = is_private(&setting) || setting.ends_with("_key");
    row.into_iter()
        .zip(columns)
        .map(|(cell, (column, _))| match cell {
            Some(text) if !text.is_empty() && (is_private(column) || (hide_value && column == "value") || holds_private(&text)) => Some("(not shown)".into()),
            other => other,
        })
        .collect()
}

fn short(text: &str) -> String {
    let one_line: String = text.chars().take(161).map(|c| if c.is_control() { ' ' } else { c }).collect();
    if one_line.chars().count() > 160 { format!("{}…", one_line.chars().take(160).collect::<String>()) } else { one_line }
}

fn cell(value: &Option<String>, whole: bool) -> String {
    match value {
        None => r#"<span class="muted">NULL</span>"#.into(),
        Some(t) if whole => esc(&t.chars().take(50_000).collect::<String>()),
        Some(t) => esc(&short(t)),
    }
}

/// Read, and draw what was read. Done where the site's files are.
pub(crate) async fn draw(state: &AppState, tenant: &Tenant, base: &str, table: Option<&str>, query: &HashMap<String, String>) -> Result<String> {
    let mut db = Db::open(state, tenant).await?;
    let drawn = match table {
        None => list(&mut db, base, query.contains_key("all")).await,
        Some(t) => rows(&mut db, base, t, query).await,
    };
    db.close().await;
    drawn
}

/// `GET …/database` and `GET …/database/{table}`.
async fn show(state: AppState, headers: HeaderMap, id: String, table: Option<String>, query: HashMap<String, String>) -> Response {
    let result = async {
        let here = Here::look(&state, &headers, Side::Owner, &id, StaffRole::Owner).await?;
        let base = format!("{}/database", here.base());
        let inner = if !state.tools.passes.has(&here.actor(), &id) {
            format!(
                r#"<div class="card padded lead-in"><h2>The site’s database</h2><p>Look at the tables of this site and what is in them. Nothing can be changed from here, and passwords and keys are not shown.</p>
<p>{} It stays open for 30 minutes, and is noted in the site’s activity.</p>{}</div>"#,
                if here.tenant.is_own() { "" } else { "It holds the personal details of this customer’s members, so open it only to help them." },
                view::action_button(&format!("{base}/open"), "Open", "", None)
            )
        } else {
            let look = crate::agent::Ask::Database { site: id.clone(), base: base.clone(), table: table.clone(), query: query.clone() };
            match crate::agent::ask(&state, look).await {
                Ok(html) => html.as_str().unwrap_or("").to_string(),
                Err(e) if e.is_public() => view::banner(BannerKind::Error, &esc(&e.public_message())),
                Err(e) => return Err(e),
            }
        };
        here.page(&state, &headers, Part::Database, &query, &inner).await
    }.await;
    crate::here::page_or_sign_in(&state, &headers, Side::Owner, result)
}

pub async fn page(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    show(state, headers, id, None, query).await
}

pub async fn table(State(state): State<AppState>, headers: HeaderMap, Path((id, table)): Path<(String, String)>, Query(query): Query<HashMap<String, String>>) -> Response {
    show(state, headers, id, Some(table), query).await
}

async fn list(db: &mut Db, base: &str, all: bool) -> Result<String> {
    let tables = db.tables().await?;
    let counts = db.counts(&tables).await?;
    let filled = tables.iter().filter(|t| counts.get(*t).copied().unwrap_or(0) > 0).count();
    let rows: String = tables
        .iter()
        .filter_map(|t| {
            let n = counts.get(t).copied().unwrap_or(0);
            (all || n > 0).then(|| format!(
                r#"<tr><td><a class="lead mono" href="{base}/{}">{}</a></td><td class="num">{}</td></tr>"#,
                attr(&view::urlencode(t)), esc(t), view::number(n)
            ))
        })
        .collect();
    Ok(format!(
        "{}{}{}",
        view::seg_bar(&[
            (base.to_string(), "With something in them".into(), Some(filled as i64), !all),
            (format!("{base}?all=1"), "Every table".into(), Some(tables.len() as i64), all),
        ]),
        view::table(&["Table", "num:Rows"], &if rows.is_empty() { view::empty_row(2, "Every table is empty.") } else { rows }),
        view::action_button(&format!("{base}/close"), "Close the database", "text", None),
    ))
}

async fn rows(db: &mut Db, base: &str, table: &str, query: &HashMap<String, String>) -> Result<String> {
    if !db.tables().await?.iter().any(|t| t == table) {
        return Err(ProError::NotFound("There is no such table.".into()));
    }
    let columns = db.columns(table).await?;
    if columns.is_empty() {
        return Err(ProError::NotFound("That table has no columns.".into()));
    }
    let get = |k: &str| query.get(k).map(|v| v.trim()).unwrap_or("");
    // Only names the table really has go into a query, and what is hidden
    // cannot be guessed at by searching.
    let settings = columns.iter().any(|(c, _)| c == "key");
    let open = |c: &str| !is_private(c) && !(settings && c == "value");
    let known = |name: &str| columns.iter().map(|(c, _)| c).find(|c| *c == name && open(c)).cloned();
    let (column, has) = (known(get("in")), get("has"));
    let sort = known(get("sort"));
    let down = get("down") == "1";
    let condition = match (&column, has) {
        (Some(c), h) if !h.is_empty() => format!(
            " WHERE {}{}",
            db.contains(c, h),
            // Nor in a document that is hidden for what is in it.
            PRIVATE.iter().map(|p| format!(" AND NOT ({})", db.contains(c, &format!("{p}\":")))).collect::<String>()
        ),
        _ => String::new(),
    };
    let from = format!("FROM {}{condition}", db.name(table));
    let total: i64 = db.ask(&format!("SELECT COUNT(*) {from}")).await?.first().and_then(|r| r[0].as_deref()?.parse().ok()).unwrap_or(0);
    let names = columns.iter().map(|(c, _)| db.name(c)).collect::<Vec<_>>().join(", ");
    let order = format!("ORDER BY {}{}", db.name(sort.as_deref().unwrap_or(&columns[0].0)), if down { " DESC" } else { "" });
    let link = |change: &[(&str, String)]| {
        let mut q: Vec<(&str, String)> = vec![
            ("in", column.clone().unwrap_or_default()), ("has", has.to_string()), ("sort", sort.clone().unwrap_or_default()),
            ("down", if down { "1".into() } else { String::new() }),
        ];
        for (k, v) in change {
            q.retain(|(o, _)| o != k);
            q.push((k, v.clone()));
        }
        let q: String = q.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}={}", view::urlencode(v))).collect::<Vec<_>>().join("&");
        format!("{base}/{}?{q}", view::urlencode(table))
    };
    let back = |href: String, label: &str| format!(r#"<p class="crumb"><a href="{}">{label}</a></p>"#, attr(&href));

    // One row, with everything in it.
    if let Ok(at) = get("at").parse::<i64>() {
        let row = db.ask(&format!("SELECT {names} {from} {order} LIMIT 1 OFFSET {}", at.max(0))).await?.into_iter().next().ok_or_else(|| ProError::NotFound("There is no such row.".into()))?;
        let body: String = shown(&columns, row)
            .iter()
            .zip(&columns)
            .map(|(value, (c, kind))| format!(r#"<tr><td class="mono">{}<span class="sub">{}</span></td><td class="wrap whole">{}</td></tr>"#, esc(c), esc(&kind.to_lowercase()), cell(value, true)))
            .collect();
        return Ok(format!("{}{}{}", back(link(&[("page", (at / PER_PAGE + 1).to_string())]), &esc(&format!("Back to {table}"))), view::section(&format!("One row of {table}")), view::table(&["Column", "Value"], &body)));
    }

    let page = get("page").parse::<i64>().unwrap_or(1).max(1);
    let found = db.ask(&format!("SELECT {names} {from} {order} LIMIT {PER_PAGE} OFFSET {}", (page - 1) * PER_PAGE)).await?;
    let head: String = columns
        .iter()
        .map(|(c, kind)| {
            let on = sort.as_deref() == Some(c.as_str());
            let mark = if !on { "" } else if down { " ↓" } else { " ↑" };
            if is_private(c) {
                return format!(r#"<th title="{}">{}</th>"#, attr(kind), esc(c));
            }
            format!(r#"<th title="{}"><a href="{}">{}{mark}</a></th>"#, attr(kind), attr(&link(&[("sort", c.clone()), ("down", if on && !down { "1".into() } else { String::new() })])), esc(c))
        })
        .collect();
    let body: String = found
        .into_iter()
        .enumerate()
        .map(|(n, row)| {
            let at = (page - 1) * PER_PAGE + n as i64;
            format!(
                r#"<tr><td><a href="{}">Open</a></td>{}</tr>"#,
                attr(&link(&[("at", at.to_string())])),
                shown(&columns, row).iter().map(|v| format!("<td>{}</td>", cell(v, false))).collect::<String>()
            )
        })
        .collect();
    let options: String = columns
        .iter()
        .filter(|(c, _)| open(c))
        .map(|(c, _)| format!(r#"<option value="{0}"{1}>{0}</option>"#, attr(c), view::flag("selected", column.as_deref() == Some(c.as_str()))))
        .collect();
    let pages = (total + PER_PAGE - 1) / PER_PAGE;
    let mut foot = String::new();
    if pages > 1 {
        if page > 1 {
            foot.push_str(&format!(r#"<a class="btn text small" href="{}">Previous</a>"#, attr(&link(&[("page", (page - 1).to_string())]))));
        }
        foot.push_str(&format!(r#"<span class="muted">Page {page} of {}</span>"#, view::number(pages)));
        if page < pages {
            foot.push_str(&format!(r#"<a class="btn text small" href="{}">Next</a>"#, attr(&link(&[("page", (page + 1).to_string())]))));
        }
    }
    Ok(format!(
        r#"{crumb}{section}<form method="get" action="{base}/{t}" class="card log-bar">{field}{select}<button class="btn tonal" type="submit">Search</button></form>
<div class="card"><div class="tbl-wrap"><table class="tbl data"><thead><tr><th></th>{head}</tr></thead><tbody>{body}</tbody></table></div></div><div class="pager">{foot}</div>"#,
        crumb = back(base.to_string(), "All tables"),
        section = view::section(&format!("{table}, {} row{}", view::number(total), if total == 1 { "" } else { "s" })),
        t = attr(&view::urlencode(table)),
        field = view::field_full("has", "Contains", "search", has, None, ""),
        select = view::select("in", "In column", &options, None, false),
        body = if body.is_empty() { view::empty_row(columns.len() + 1, "No rows.") } else { body },
    ))
}

/// `POST …/database/{open|close}`.
pub async fn door(State(state): State<AppState>, headers: HeaderMap, Path((id, what)): Path<(String, String)>) -> Response {
    let back = format!("/owner/sites/{id}/database");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, Side::Owner, &id, StaffRole::Owner).await?;
        if what == "open" {
            state.tools.passes.give(&here.actor(), &id);
            here.note(&state, "tenant.database_opened", json!({"by": here.email()})).await;
            Ok(reply::redirect(&back))
        } else {
            state.tools.passes.take(&here.actor(), &id);
            Ok(redirect_with(&back, Flash::ok("The database is closed.")))
        }
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_is_for_one_person_and_one_site() {
        let p = Passes::default();
        p.give("staff:1", "a");
        assert!(p.has("staff:1", "a") && !p.has("staff:2", "a") && !p.has("staff:1", "b"));
        p.take("staff:1", "a");
        assert!(!p.has("staff:1", "a"));
    }

    #[test]
    fn passwords_and_keys_are_not_shown() {
        let c = |names: &[&str]| names.iter().map(|n| (n.to_string(), String::new())).collect::<Vec<_>>();
        let r = |v: &[&str]| v.iter().map(|t| Some(t.to_string())).collect::<Cells>();
        assert_eq!(shown(&c(&["email", "password"]), r(&["a@b.c", "$2a$"])), r(&["a@b.c", "(not shown)"]));
        assert_eq!(shown(&c(&["key", "value"]), r(&["stripe_connect_secret_key", "sk_live"])), r(&["stripe_connect_secret_key", "(not shown)"]));
        assert_eq!(shown(&c(&["key", "value"]), r(&["title", "Hello"])), r(&["title", "Hello"]));
        // In a document as well, and only when there is something in it.
        assert_eq!(shown(&c(&["key", "value"]), r(&["mail", r#"{"host":"x","auth":{"password":"p"}}"#])), r(&["mail", "(not shown)"]));
        assert_eq!(shown(&c(&["key", "value"]), r(&["mail", r#"{"host":"x","password":""}"#])), r(&["mail", r#"{"host":"x","password":""}"#]));
        assert_eq!(shown(&c(&["id", "credentials"]), r(&["1", "abc"])), r(&["1", "(not shown)"]));
    }

    #[tokio::test]
    async fn a_database_can_be_read_and_not_written() {
        let file = std::env::temp_dir().join(format!("pro-look-{}.db", pro_core::ids::object_id()));
        let mut make = SqliteConnectOptions::new().filename(&file).create_if_missing(true).connect().await.unwrap();
        make.execute("CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT, body BLOB, views REAL)").await.unwrap();
        make.execute("INSERT INTO posts VALUES (1, 'O''Brien', x'ff00', 1.5), (2, NULL, NULL, 2)").await.unwrap();
        make.execute("CREATE TABLE \"odd\"\"name\" (a)").await.unwrap();
        make.execute("CREATE TABLE settings (key TEXT, value TEXT)").await.unwrap();
        make.execute("INSERT INTO settings VALUES ('stripe_secret_key', 'sk_live_abc'), ('title', 'Hello')").await.unwrap();
        make.execute("CREATE TABLE notes (id INTEGER, body TEXT)").await.unwrap();
        make.execute("INSERT INTO notes VALUES (1, '{\"password\":\"hunter2\"}')").await.unwrap();
        make.close().await.unwrap();
        let mut db = Db::Sqlite(SqliteConnectOptions::new().filename(&file).read_only(true).connect().await.unwrap());
        assert_eq!(db.tables().await.unwrap(), ["notes", "odd\"name", "posts", "settings"]);
        let tables = db.tables().await.unwrap();
        assert_eq!(db.counts(&tables).await.unwrap()["posts"], 2);
        let q = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>();
        let html = rows(&mut db, "/d", "posts", &q(&[("in", "title"), ("has", "o'brien")])).await.unwrap();
        assert!(html.contains("O&#39;Brien") && html.contains("(2 bytes)") && html.contains("1.5") && html.contains(", 1 row"));
        assert!(rows(&mut db, "/d", "posts", &q(&[("in", "id) OR 1=1 --"), ("has", "x")])).await.unwrap().contains("2 rows"), "an unknown column is left out");
        let hidden = rows(&mut db, "/d", "settings", &q(&[("in", "value"), ("has", "sk_live_a")])).await.unwrap();
        assert!(hidden.contains("2 rows") && !hidden.contains("sk_live_abc"), "what is hidden cannot be searched for");
        let hidden = rows(&mut db, "/d", "notes", &q(&[("in", "body"), ("has", "hunter2")])).await.unwrap();
        assert!(hidden.contains("0 rows") || hidden.contains("No rows"), "{hidden}");
        assert!(rows(&mut db, "/d", "posts; DROP TABLE posts", &q(&[])).await.is_err());
        assert!(rows(&mut db, "/d", "odd\"name", &q(&[])).await.unwrap().contains("No rows."));
        assert!(rows(&mut db, "/d", "posts", &q(&[("at", "1")])).await.unwrap().contains("NULL"));
        assert!(db.ask("DELETE FROM posts").await.is_err());
        db.close().await;
        let _ = std::fs::remove_file(&file);
    }
}
