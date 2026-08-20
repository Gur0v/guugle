# Guugle

A small, self-hosted AI search engine written in Rust.

Guugle uses a local [SearXNG](https://docs.searxng.org/) instance to search the web, crawls the returned pages, and passes the collected content to a local [Ollama](https://ollama.com/) model to generate an answer with inline source citations.

## Features

* Local web search through SearXNG
* Local AI responses through Ollama
* Automatic search-query rewriting
* Fetches and extracts text from search results
* Basic `robots.txt` support
* Streaming responses using Server-Sent Events
* Inline citations linked to the original sources
* Very small dependency footprint
* Single Rust binary with the frontend embedded

## Requirements

You need:

* Rust and Cargo
* A running SearXNG instance on `127.0.0.1:8888`
* A running Ollama instance on `127.0.0.1:11434`
* The `gemma4:e4b-it-qat` model installed in Ollama

Install the model with:

```sh
ollama pull gemma4:e4b-it-qat
```

## Running

Clone the repository and build it:

```sh
cargo build --release
```

Then run:

```sh
./target/release/guugle
```

Guugle listens on:

```text
http://127.0.0.1:5000
```

Open that address in a browser and enter a question.

## How it works

A query goes through roughly this process:

```text
Question
   ↓
Ollama rewrites the query
   ↓
SearXNG searches the web
   ↓
Top 5 results are selected
   ↓
Guugle fetches their pages
   ↓
HTML is stripped down to text
   ↓
Content is sent to Ollama
   ↓
Streaming answer with citations
```

The original question is still sent to the final model. The rewritten query is only used to improve web search results.

## Configuration

The main settings are currently defined directly in `src/main.rs`:

```rust
const SEARXNG_URL: &str = "http://127.0.0.1:8888";
const OLLAMA_URL: &str = "http://127.0.0.1:11434";
const MODEL: &str = "gemma4:e4b-it-qat";
const NUM_SOURCES: usize = 5;
```

Page content is limited to 1500 characters per source, and Ollama is configured with an 8192-token context window.

## Limitations

Guugle is intentionally simple.

The `robots.txt` implementation currently supports only basic `User-agent: *` and `Disallow` rules. It does not implement `Allow`, wildcards, or `Crawl-delay`.

HTML extraction is also deliberately basic. It strips tags, scripts, and styles rather than trying to understand the structure of a page.

There is no database, authentication, configuration file, or JavaScript framework. It is basically a Rust HTTP server glued to SearXNG and Ollama.
