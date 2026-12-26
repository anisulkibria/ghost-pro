//! The way to the agent from the platform's other programs.
//!
//! One question per connection: a line of JSON there, a line of JSON back. It
//! is a socket on this machine, open to the platform's own user only. A
//! second server would be reached with the same questions over the network.
use pro_core::{ProError, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[derive(Debug, Clone)]
pub struct Link {
    path: PathBuf,
}

impl Link {
    pub fn new(path: &Path) -> Self {
        Self { path: path.to_path_buf() }
    }

    pub async fn ask(&self, question: &Value) -> Result<Value> {
        let away = |e: std::io::Error| {
            tracing::debug!("the agent at {}: {e}", self.path.display());
            ProError::Unavailable("The part of the platform that runs the sites is restarting. Please try again in a moment.".into())
        };
        let stream = UnixStream::connect(&self.path).await.map_err(away)?;
        let (read, mut write) = stream.into_split();
        let mut line = question.to_string();
        line.push('\n');
        write.write_all(line.as_bytes()).await.map_err(away)?;
        let mut answer = String::new();
        BufReader::new(read).read_line(&mut answer).await.map_err(away)?;
        let v: Value = serde_json::from_str(&answer)
            .map_err(|_| ProError::Unavailable("The part of the platform that runs the sites stopped while it was working on this.".into()))?;
        match v.get("problem") {
            Some(p) => Err(ProError::from_wire(p)),
            None => Ok(v["answer"].clone()),
        }
    }
}

/// How an answer goes back.
pub fn answer(result: Result<Value>) -> String {
    let v = match result {
        Ok(v) => json!({ "answer": v }),
        Err(e) => {
            if !e.is_public() {
                tracing::error!("{e}");
            }
            json!({ "problem": e.to_wire() })
        }
    };
    format!("{v}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_answer_and_a_refusal_come_across_as_they_were() {
        let path = std::path::PathBuf::from(format!("/tmp/vp-{}.sock", &pro_core::ids::object_id()[16..]));
        let link = Link::new(&path);
        assert_eq!(link.ask(&json!({})).await.unwrap_err().status(), 503, "nobody is there");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            for back in [Ok(json!({"n": 1})), Err(ProError::Conflict("“ada” is taken.".into()))] {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                assert_eq!(line, "{\"do\":\"x\"}\n");
                write.write_all(answer(back).as_bytes()).await.unwrap();
            }
        });
        assert_eq!(link.ask(&json!({"do": "x"})).await.unwrap()["n"], 1);
        let refused = link.ask(&json!({"do": "x"})).await.unwrap_err();
        assert_eq!((refused.status(), refused.to_string().as_str()), (409, "“ada” is taken."));
        let _ = std::fs::remove_file(&path);
    }
}
