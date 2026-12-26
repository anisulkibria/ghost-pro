//! `vuuut-pro sites` and `vuuut-pro site …`: the API from a terminal, on this
//! computer or any other.
use pro_core::{ProError, Result};
use reqwest::Method;
use serde_json::{json, Value};
use std::io::Write;

use crate::cli::Args;

struct Api {
    base: String,
    key: String,
    client: reqwest::Client,
}

fn setting(args: &Args, flag: &str, env: &str) -> Result<String> {
    args.get(flag).map(str::to_string).or_else(|| std::env::var(env).ok()).filter(|v| !v.trim().is_empty()).ok_or_else(|| {
        ProError::Config(format!("set {env}, or add --{flag}. Keys are made in the dashboard, under API"))
    })
}

impl Api {
    fn new(args: &Args) -> Result<Api> {
        let url = setting(args, "url", "VUUUT_PRO_URL")?;
        let url = url.trim_end_matches('/').to_string();
        let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"].iter().any(|l| url.starts_with(l)) || url.split(['/', ':']).any(|p| p.ends_with(".localhost"));
        if !url.starts_with("https://") && !(url.starts_with("http://") && local) {
            return Err(ProError::Config("the address has to begin with https://, or the key could be read on the way".into()));
        }
        Ok(Api { base: format!("{url}/api/v1"), key: setting(args, "key", "VUUUT_PRO_KEY")?, client: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().map_err(ProError::internal)? })
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Result<reqwest::Response> {
        let mut request = self.client.request(method, format!("{}{path}", self.base)).bearer_auth(&self.key);
        if let Some(b) = body {
            request = request.json(&b);
        }
        let answer = request.send().await.map_err(|e| ProError::Unavailable(format!("could not reach {}: {e}", self.base)))?;
        if answer.status().is_success() {
            return Ok(answer);
        }
        let status = answer.status();
        let said = answer.json::<Value>().await.ok().and_then(|v| v["errors"][0]["message"].as_str().map(String::from));
        Err(ProError::BadRequest(said.unwrap_or_else(|| format!("{} answered {status}. Is that the address of a Vuuut Pro platform?", self.base))))
    }

    async fn json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        self.send(method, path, body).await?.json().await.map_err(|e| ProError::Unavailable(format!("the answer could not be read: {e}")))
    }
}

/// A name in an address. What a site or backup is called never has more.
fn part(name: &str) -> Result<&str> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')) {
        return Err(ProError::BadRequest(format!("{name:?} is not the name of anything")));
    }
    Ok(name)
}

/// Lines in columns, as wide as they need to be.
fn columns(rows: &[Vec<String>]) {
    let wide: Vec<usize> = (0..rows.first().map_or(0, Vec::len)).map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0)).collect();
    for r in rows {
        let line: String = r.iter().zip(&wide).map(|(c, w)| format!("{c:<w$}  ")).collect();
        println!("{}", line.trim_end());
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn table(list: &Value, fields: &[&str], none: &str) {
    let mut rows = vec![fields.iter().map(|f| f.to_uppercase().replace('_', " ")).collect::<Vec<_>>()];
    rows.extend(list.as_array().into_iter().flatten().map(|v| fields.iter().map(|f| text(&v[*f])).collect()));
    if rows.len() == 1 {
        println!("{none}");
    } else {
        columns(&rows);
    }
}

pub async fn run(args: Args) -> Result<()> {
    let words: Vec<&str> = args.1.iter().map(String::as_str).collect();
    let api = Api::new(&args)?;
    let raw = args.flag("json");
    let show = |v: &Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    match words[..] {
        [] | ["list"] => {
            let v = api.json(Method::GET, "/sites", None).await?;
            if raw { show(&v) } else { table(&v["sites"], &["address", "name", "status", "plan", "version", "url"], "No sites yet.") }
        }
        ["show", site] => {
            let v = api.json(Method::GET, &format!("/sites/{}", part(site)?), None).await?;
            if raw { show(&v) } else { columns(&v["site"].as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()).map(|(k, v)| vec![k.replace('_', " "), text(v)]).collect::<Vec<_>>()) }
        }
        ["new", address] => {
            let get = |k: &str| args.get(k).unwrap_or("").to_string();
            let password = match std::env::var("VUUUT_PRO_SITE_PASSWORD") {
                Ok(p) => p,
                Err(_) => ask("Password for the site's admin (at least 10 characters)")?,
            };
            let v = api.json(Method::POST, "/sites", Some(json!({
                "address": address, "name": args.get("name").unwrap_or(address), "plan": get("plan"), "theme": get("theme"),
                "owner": {"name": get("owner-name"), "email": get("owner-email"), "password": password},
            }))).await?;
            if raw { show(&v) } else {
                println!("{} is {}.", text(&v["site"]["url"]), if v["site"]["status"] == "active" { "ready" } else { "being made" });
                if let Some(at) = v["pay_at"].as_str() {
                    println!("It opens once it is paid for: {at}");
                }
            }
        }
        ["restart", site] => {
            let v = api.json(Method::POST, &format!("/sites/{}/restart", part(site)?), None).await?;
            if raw { show(&v) } else { println!("Restarted.") }
        }
        ["update", site] => {
            let v = api.json(Method::POST, &format!("/sites/{}/update", part(site)?), None).await?;
            if raw { show(&v) } else { println!("Vuuut {} is being installed. The site is backed up first.", text(&v["updating_to"])) }
        }
        ["backup", site] => {
            let v = api.json(Method::POST, &format!("/sites/{}/backups", part(site)?), None).await?;
            if raw { show(&v) } else { println!("{}", text(&v["message"])) }
        }
        ["backups", site] => {
            let v = api.json(Method::GET, &format!("/sites/{}/backups", part(site)?), None).await?;
            if raw { show(&v) } else { table(&v["backups"], &["id", "created_at", "size_bytes", "reason"], "No backups yet.") }
        }
        ["download", site, ref more @ ..] if more.len() < 2 => {
            let site = part(site)?;
            let id = match more.first() {
                Some(id) => part(id)?.to_string(),
                None => text(&api.json(Method::GET, &format!("/sites/{site}/backups"), None).await?["backups"][0]["id"]),
            };
            if id.is_empty() {
                return Err(ProError::NotFound("this site has no backup yet".into()));
            }
            let to = args.get("to").map(str::to_string).unwrap_or_else(|| format!("{site}-{id}.zip"));
            let mut answer = api.send(Method::GET, &format!("/sites/{site}/backups/{id}"), None).await?;
            // Not over a file that is there: the backup of yesterday may be it.
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&to).map_err(|e| ProError::Config(format!("{to}: {e}")))?;
            let mut size = 0;
            while let Some(piece) = answer.chunk().await.map_err(|e| ProError::Unavailable(format!("the download stopped: {e}")))? {
                size += piece.len();
                file.write_all(&piece)?;
            }
            println!("{to}, {}", pro_core::plans::bytes_display(size as i64));
        }
        ["domains", site] => {
            let v = api.json(Method::GET, &format!("/sites/{}/domains", part(site)?), None).await?;
            if raw { show(&v) } else { table(&v["domains"], &["domain", "status", "primary", "problem"], "No domains.") }
        }
        ["add-domain", site, domain] => {
            let v = api.json(Method::POST, &format!("/sites/{}/domains", part(site)?), Some(json!({"domain": domain}))).await?;
            if raw { show(&v) } else {
                println!("Added. Set these records where the domain is managed:\n");
                table(&v["dns"], &["type", "name", "value"], "");
            }
        }
        ["delete", site] => {
            if !args.flag("yes") {
                return Err(ProError::BadRequest(format!("this closes {site} and deletes it in 30 days. Add --yes if you mean it")));
            }
            let v = api.json(Method::DELETE, &format!("/sites/{}", part(site)?), None).await?;
            if raw { show(&v) } else { println!("Closed. It is deleted after {}. Until then you can keep it, in the dashboard.", text(&v["site"]["delete_after"])) }
        }
        _ => return Err(ProError::BadRequest("that is not something a site can do. See: vuuut-pro help".into())),
    }
    Ok(())
}

fn ask(what: &str) -> Result<String> {
    eprint!("{what}: ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}
