use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{SystemTime, UNIX_EPOCH};

const SEARXNG_URL: &str = "http://127.0.0.1:8888";
const OLLAMA_URL: &str = "http://127.0.0.1:11434";
const MODEL: &str = "gemma4:e4b-it-qat";
const NUM_SOURCES: usize = 5;

fn log(msg: &str) {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    eprintln!("[{secs}] {msg}");
}

struct Source {
    title: String,
    url: String,
    snippet: String,
}

fn fetch_sources(query: &str) -> Result<Vec<Source>, String> {
    log(&format!("searxng request: q=\"{query}\""));
    let resp = ureq::get(&format!("{SEARXNG_URL}/search"))
        .query("q", query)
        .query("format", "json")
        .set("User-Agent", "guugle/0.1")
        .call()
        .map_err(|e| format!("searxng request failed: {e}"))?;

    let body: Value = resp.into_json().map_err(|e| format!("bad json from searxng: {e}"))?;
    let results = body["results"].as_array().cloned().unwrap_or_default();

    let sources: Vec<Source> = results
        .iter()
        .take(NUM_SOURCES)
        .map(|r| {
            let title = r["title"].as_str().unwrap_or("").to_string();
            let url = r["url"].as_str().unwrap_or("").to_string();
            let snippet = r["content"].as_str().unwrap_or("").to_string();

            let content = match fetch_page_text(&url) {
                Ok(text) if !text.is_empty() => {
                    log(&format!("crawled {url} ({} chars)", text.len()));
                    text
                }
                Ok(_) => {
                    log(&format!("crawled {url} but got no text, using snippet"));
                    snippet
                }
                Err(e) => {
                    log(&format!("skipped crawling {url}: {e}"));
                    snippet
                }
            };

            Source { title, url, snippet: content }
        })
        .collect();

    log(&format!("searxng returned {} sources", sources.len()));
    Ok(sources)
}

// ponytail: robots.txt parsing here only understands a flat User-agent: *
// block with Disallow lines and prefix matching, no wildcards, no Allow
// overrides, no crawl-delay. upgrade path is a real robots.txt crate if a
// site's rules turn out to need more than that.
fn robots_txt_url(url: &str) -> Option<String> {
    let scheme = url.split("://").next()?;
    let host = url.split("://").nth(1)?.split('/').next()?;
    Some(format!("{scheme}://{host}/robots.txt"))
}

fn url_path(url: &str) -> String {
    match url.split("://").nth(1).and_then(|rest| rest.find('/').map(|i| rest[i..].to_string())) {
        Some(path) => path,
        None => "/".to_string(),
    }
}

fn path_disallowed(robots_body: &str, path: &str) -> bool {
    let mut in_wildcard_block = false;
    let mut disallowed = false;
    for line in robots_body.lines() {
        let line = line.trim();
        let lower = line.to_lowercase();
        if let Some(agent) = lower.strip_prefix("user-agent:") {
            in_wildcard_block = agent.trim() == "*";
        } else if in_wildcard_block {
            if let Some(rule) = lower.strip_prefix("disallow:") {
                let rule = rule.trim();
                if !rule.is_empty() && path.starts_with(rule) {
                    disallowed = true;
                }
            }
        }
    }
    disallowed
}

fn is_crawl_allowed(url: &str) -> bool {
    let robots_url = match robots_txt_url(url) {
        Some(u) => u,
        None => return true,
    };
    let body = match ureq::get(&robots_url)
        .set("User-Agent", "guugle/0.1")
        .timeout(std::time::Duration::from_secs(3))
        .call()
    {
        Ok(resp) => resp.into_string().unwrap_or_default(),
        Err(_) => return true, // no robots.txt, or unreachable, default to allowed
    };
    !path_disallowed(&body, &url_path(url))
}

fn strip_html(html: &str) -> String {
    let script = regex::Regex::new(r"(?is)<script[^>]*>.*?</script>").unwrap();
    let style = regex::Regex::new(r"(?is)<style[^>]*>.*?</style>").unwrap();
    let tags = regex::Regex::new(r"(?s)<[^>]*>").unwrap();
    let whitespace = regex::Regex::new(r"\s+").unwrap();

    let no_script = script.replace_all(html, " ");
    let no_style = style.replace_all(&no_script, " ");
    let no_tags = tags.replace_all(&no_style, " ");
    whitespace.replace_all(&no_tags, " ").trim().to_string()
}

const MAX_PAGE_CHARS: usize = 1500;

fn fetch_page_text(url: &str) -> Result<String, String> {
    if !is_crawl_allowed(url) {
        return Err("disallowed by robots.txt".to_string());
    }
    let resp = ureq::get(url)
        .set("User-Agent", "guugle/0.1")
        .timeout(std::time::Duration::from_secs(5))
        .call()
        .map_err(|e| format!("fetch failed: {e}"))?;
    let html = resp.into_string().map_err(|e| format!("bad body: {e}"))?;
    let text = strip_html(&html);
    Ok(text.chars().take(MAX_PAGE_CHARS).collect())
}

fn build_prompt(query: &str, sources: &[Source]) -> String {
    if sources.is_empty() {
        return format!("Answer this question as best you can, no sources were found: {query}");
    }
    let mut lines = vec![format!("Question: {query}"), String::new(), "Sources:".to_string()];
    for (i, s) in sources.iter().enumerate() {
        lines.push(format!("[{}] {}: {}", i + 1, s.title, s.snippet));
    }
    lines.push(String::new());
    lines.push(
        "Answer using only the sources above. Cite them inline like [1] or [2]. If the sources don't cover something, say so."
            .to_string(),
    );
    lines.join("\n")
}

fn write_sse(client: &mut TcpStream, event: &str, data: &Value) -> std::io::Result<()> {
    let frame = format!("event: {event}\ndata: {data}\n\n");
    client.write_all(frame.as_bytes())?;
    client.flush()
}

// ureq already de-chunks the transport encoding for us, so all we have to do
// is split the byte stream into NDJSON lines as they arrive.
fn stream_ollama(client: &mut TcpStream, prompt: &str) -> Result<(), String> {
    log("sending prompt to ollama");
    let resp = ureq::post(&format!("{OLLAMA_URL}/api/chat"))
        .send_json(json!({
            "model": MODEL,
            "messages": [{"role": "user", "content": prompt}],
            "stream": true,
            "options": { "num_ctx": 8192 },
        }))
        .map_err(|e| format!("ollama request failed: {e}"))?;

    let mut reader = resp.into_reader();
    let mut buf = [0u8; 4096];
    let mut leftover = String::new();

    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("ollama stream read failed: {e}"))?;
        if n == 0 {
            break;
        }
        leftover.push_str(&String::from_utf8_lossy(&buf[..n]));

        while let Some(pos) = leftover.find('\n') {
            let line: String = leftover.drain(..=pos).collect();
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parsed: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(e) => {
                    log(&format!("skipping bad json line from ollama: {e}"));
                    continue;
                }
            };
            if let Some(token) = parsed["message"]["content"].as_str() {
                if !token.is_empty() {
                    let _ = write_sse(client, "token", &json!(token));
                }
            }
            if parsed["done"].as_bool().unwrap_or(false) {
                let reason = parsed["done_reason"].as_str().unwrap_or("unknown");
                log(&format!("ollama stream done, reason: {reason}"));
                return Ok(());
            }
        }
    }
    Ok(())
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn handle_ask(stream: &mut TcpStream, query: &str) {
    log(&format!("query received: \"{query}\""));
    let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    if stream.write_all(headers.as_bytes()).is_err() {
        return;
    }

    let search_query = match rewrite_query(query) {
        Ok(q) => q,
        Err(e) => {
            log(&format!("rewrite failed, falling back to original query: {e}"));
            query.to_string()
        }
    };
    let _ = write_sse(stream, "search_query", &json!(search_query));

    let sources = match fetch_sources(&search_query) {
        Ok(s) => s,
        Err(e) => {
            log(&format!("search failed: {e}"));
            let _ = write_sse(stream, "error", &json!(e));
            return;
        }
    };

    let sources_json: Vec<Value> = sources
        .iter()
        .map(|s| json!({ "title": s.title, "url": s.url, "snippet": s.snippet }))
        .collect();
    let _ = write_sse(stream, "sources", &json!(sources_json));

    // note: build_prompt still gets the original query, not the rewritten
    // one, the rewrite is only meant to help search, the model should
    // still answer the question the way the person actually asked it
    let prompt = build_prompt(query, &sources);
    if let Err(e) = stream_ollama(stream, &prompt) {
        log(&format!("ollama failed: {e}"));
        let _ = write_sse(stream, "error", &json!(e));
        return;
    }

    let _ = write_sse(stream, "done", &json!(true));
    log("request complete");
}

fn serve_index(stream: &mut TcpStream) {
    let body = include_str!("../index.html");
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn handle_connection(mut stream: TcpStream) {
    let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream for reading"));

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    log(&format!("{peer} -> {}", request_line.trim()));

    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line == "\r\n" {
            break;
        }
    }

    let path = request_line.trim().split(' ').nth(1).unwrap_or("/");

    if path == "/" {
        serve_index(&mut stream);
    } else if let Some(query_part) = path.strip_prefix("/ask?") {
        let q = query_part
            .split('&')
            .find_map(|kv| kv.strip_prefix("q="))
            .map(|raw| url_decode(raw))
            .unwrap_or_default();
        handle_ask(&mut stream, &q);
    } else {
        log(&format!("404 for path {path}"));
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    }
}

fn build_rewrite_prompt(query: &str) -> String {
    format!(
        "Rewrite the following as a short, effective web search query. \
         Output only the search query itself, no explanation, no quotes: {query}"
    )
}

fn rewrite_query(query: &str) -> Result<String, String> {
    log(&format!("rewriting query: \"{query}\""));
    let prompt = build_rewrite_prompt(query);
    let resp = ureq::post(&format!("{OLLAMA_URL}/api/chat"))
        .send_json(json!({
            "model": MODEL,
            "messages": [{"role": "user", "content": prompt}],
            "stream": false,
        }))
        .map_err(|e| format!("rewrite request failed: {e}"))?;

    let body: Value = resp.into_json().map_err(|e| format!("bad json from ollama rewrite: {e}"))?;
    let content = body["message"]["content"]
        .as_str()
        .ok_or("no content in rewrite response")?
        .trim()
        .trim_matches('"')
        .to_string();

    if content.is_empty() {
        return Err("empty rewrite result".to_string());
    }
    log(&format!("rewritten query: \"{content}\""));
    Ok(content)
}

fn main() {
    let listener = TcpListener::bind("0.0.0.0:5000").expect("failed to bind port 5000");
    log("guugle backend listening on http://127.0.0.1:5000");
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                std::thread::spawn(move || handle_connection(stream));
            }
            Err(e) => log(&format!("connection accept error: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_includes_numbered_sources() {
        let sources = vec![Source {
            title: "Foo".to_string(),
            url: "http://foo".to_string(),
            snippet: "bar baz".to_string(),
        }];
        let prompt = build_prompt("what is foo", &sources);
        assert!(prompt.contains("[1] Foo: bar baz"));
        assert!(prompt.contains("what is foo"));
    }

    #[test]
    fn prompt_handles_no_sources() {
        let prompt = build_prompt("nothing found", &[]);
        assert!(prompt.contains("no sources were found"));
    }

    #[test]
    fn url_decode_handles_percent_and_plus() {
        assert_eq!(url_decode("rx%207600"), "rx 7600");
        assert_eq!(url_decode("a+b"), "a b");
    }

    #[test]
    fn rewrite_prompt_includes_original_query() {
        let prompt = build_rewrite_prompt("what's the weather like in kyiv");
        assert!(prompt.contains("what's the weather like in kyiv"));
        assert!(prompt.contains("search query"));
    }

    #[test]
    fn robots_blocks_disallowed_path() {
        let robots = "User-agent: *\nDisallow: /private\n";
        assert!(path_disallowed(robots, "/private/page"));
        assert!(!path_disallowed(robots, "/public/page"));
    }

    #[test]
    fn strip_html_removes_tags_and_scripts() {
        let html = "<html><script>var x = 1;</script><body><p>Hello <b>world</b></p></body></html>";
        let text = strip_html(html);
        assert_eq!(text, "Hello world");
    }
}
