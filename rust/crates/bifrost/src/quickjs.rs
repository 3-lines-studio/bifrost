//! Optional in-process QuickJS SSR [`Renderer`] (`features = ["quickjs"]`).
//!
//! Runs Vite-built ES module SSR bundles (such as Svelte 5) directly inside the
//! Rust process from embedded [`include_dir::Dir`] memory — zero Bun runtime,
//! zero `/tmp` extraction, zero Unix sockets, and ~1.4 ms cold starts.

use crate::renderer::{RenderError, RenderOutput, RenderRequest, Renderer};
use bytes::Bytes;
use include_dir::Dir;
use rquickjs::loader::{Loader, Resolver};
use rquickjs::{Context, Ctx as JsCtx, Function, Module, Promise, Runtime};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{mpsc, oneshot};

struct EmbeddedResolver;

impl Resolver for EmbeddedResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &JsCtx<'js>,
        base: &str,
        name: &str,
    ) -> rquickjs::Result<String> {
        let base_dir = Path::new(base).parent().unwrap_or(Path::new(""));
        let joined = if name.starts_with("./") || name.starts_with("../") {
            let mut parts: Vec<&str> = base_dir
                .to_str()
                .unwrap_or("")
                .split('/')
                .filter(|s| !s.is_empty())
                .collect();
            for seg in name.split('/') {
                match seg {
                    "" | "." => {}
                    ".." => {
                        parts.pop();
                    }
                    s => parts.push(s),
                }
            }
            parts.join("/")
        } else {
            name.trim_start_matches('/').to_string()
        };
        Ok(joined)
    }
}

struct EmbeddedLoader {
    assets: &'static Dir<'static>,
}

impl Loader for EmbeddedLoader {
    fn load<'js>(&mut self, ctx: &JsCtx<'js>, path: &str) -> rquickjs::Result<Module<'js>> {
        let file = self.assets.get_file(path).ok_or_else(|| {
            rquickjs::Error::new_loading_message(path, "missing embedded SSR module")
        })?;
        Module::declare(ctx.clone(), path, file.contents())
    }
}

struct Job {
    entry: String,
    props_json: Vec<u8>,
    head_only: bool,
    reply: oneshot::Sender<Result<RenderOutput, RenderError>>,
}

/// In-process QuickJS SSR worker pool backed by embedded [`Dir`] modules.
pub struct QuickJsRenderer {
    workers: Vec<mpsc::Sender<Job>>,
    next: AtomicUsize,
}

const BOOTSTRAP_JS: &str = r#"
if (typeof globalThis.URL === 'undefined') {
  globalThis.URL = class URL {
    constructor(input, _base) {
      const s = String(input);
      const qIdx = s.indexOf('?');
      if (qIdx >= 0) {
        this.pathname = s.slice(0, qIdx);
        this.search = s.slice(qIdx);
      } else {
        this.pathname = s;
        this.search = '';
      }
      this.href = s;
    }
  };
}
globalThis.__bifrost_mods = new Map();
globalThis.__bifrost_render = async function(entry, propsJson, headOnly) {
  let mod = globalThis.__bifrost_mods.get(entry);
  if (!mod) {
    mod = await import(entry);
    globalThis.__bifrost_mods.set(entry, mod);
  }
  const props = JSON.parse(propsJson);
  const res = await mod.render(props, undefined, { headOnly });
  return [res.head ?? '', typeof res.body === 'string' ? res.body : ''];
};
"#;

impl QuickJsRenderer {
    /// Starts `concurrency` dedicated OS threads, each running an isolated
    /// QuickJS runtime loading ES modules directly from `assets`.
    pub fn start(assets: &'static Dir<'static>, concurrency: usize) -> Self {
        let count = concurrency.max(1);
        let mut workers = Vec::with_capacity(count);
        for _ in 0..count {
            let (tx, mut rx) = mpsc::channel::<Job>(64);
            std::thread::spawn(move || {
                let rt = Runtime::new().expect("bifrost: init QuickJS runtime");
                rt.set_loader(EmbeddedResolver, EmbeddedLoader { assets });
                let ctx = Context::full(&rt).expect("bifrost: init QuickJS context");
                ctx.with(|js| {
                    let _: () = js.eval(BOOTSTRAP_JS).expect("bifrost: init QuickJS globals");
                });

                while let Some(job) = rx.blocking_recv() {
                    let res = ctx.with(|js| -> Result<RenderOutput, RenderError> {
                        let globals = js.globals();
                        let render_fn: Function = globals
                            .get("__bifrost_render")
                            .map_err(|e| RenderError::Remote(e.to_string()))?;
                        let props_str = std::str::from_utf8(&job.props_json)
                            .map_err(|e| RenderError::Transport(e.to_string()))?;
                        let promise: Promise = render_fn
                            .call((job.entry.as_str(), props_str, job.head_only))
                            .map_err(|e| RenderError::Remote(e.to_string()))?;
                        let pair: Vec<String> = promise
                            .finish()
                            .map_err(|e| RenderError::Remote(e.to_string()))?;
                        let head = pair.first().cloned().unwrap_or_default();
                        let body = pair.get(1).cloned().unwrap_or_default();
                        Ok(RenderOutput::Buffered {
                            head: Bytes::from(head),
                            body: Bytes::from(body),
                        })
                    });
                    let _ = job.reply.send(res);
                }
            });
            workers.push(tx);
        }
        Self {
            workers,
            next: AtomicUsize::new(0),
        }
    }
}

impl Renderer for QuickJsRenderer {
    fn render<'a>(
        &'a self,
        req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        let rel_entry = if let Some(idx) = req.entry.find("ssr/") {
            req.entry[idx..].to_string()
        } else {
            req.entry.to_string()
        };
        let props_json = req.props_json.to_vec();
        let head_only = req.head_only;
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            let idx = self.next.fetch_add(1, Ordering::Relaxed) % self.workers.len();
            self.workers[idx]
                .send(Job {
                    entry: rel_entry,
                    props_json,
                    head_only,
                    reply: tx,
                })
                .await
                .map_err(|_| RenderError::Transport("quickjs worker closed".into()))?;
            rx.await
                .map_err(|_| RenderError::Transport("quickjs reply dropped".into()))?
        })
    }

    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use include_dir::{DirEntry, File};

    #[tokio::test]
    async fn renders_embedded_esm_module_in_process() {
        const CHUNK: File<'static> = File::new(
            "ssr/chunks/util.js",
            b"export function greet(n) { return 'Hello ' + n; }",
        );
        const ENTRY: File<'static> = File::new(
            "ssr/app.js",
            b"import { greet } from './chunks/util.js'; export async function render(p) { return { head: '<title>QJS</title>', body: '<h1>' + greet(p.name) + '</h1>' }; }",
        );
        static CHUNK_ENTRIES: &[DirEntry<'static>] = &[DirEntry::File(CHUNK)];
        const CHUNKS_DIR: Dir<'static> = Dir::new("ssr/chunks", CHUNK_ENTRIES);
        static SSR_ENTRIES: &[DirEntry<'static>] =
            &[DirEntry::File(ENTRY), DirEntry::Dir(CHUNKS_DIR)];
        const SSR_DIR: Dir<'static> = Dir::new("ssr", SSR_ENTRIES);
        static ROOT_ENTRIES: &[DirEntry<'static>] = &[DirEntry::Dir(SSR_DIR)];
        static ROOT: Dir<'static> = Dir::new("", ROOT_ENTRIES);

        let renderer = QuickJsRenderer::start(&ROOT, 2);
        renderer.health().await.unwrap();
        let out = renderer
            .render(RenderRequest {
                entry: "ssr/app.js",
                props_json: br#"{"name":"QuickJS"}"#,
                head_only: false,
            })
            .await
            .unwrap();
        match out {
            RenderOutput::Buffered { head, body } => {
                assert_eq!(&head[..], b"<title>QJS</title>");
                assert_eq!(&body[..], b"<h1>Hello QuickJS</h1>");
            }
            RenderOutput::Stream { .. } => panic!("expected buffered output"),
        }
    }
}
