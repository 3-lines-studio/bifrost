use crate::app_router::{
    AppRouter, app_router_view_stamp, is_rust_app_router, prepare_rust_app_router, rust_tree_stamp,
};
use crate::builder::{self, BuildOptions};
use crate::cargo::{cargo_build_dev_binary, resolve_cargo_project, which};
use crate::print_route_table;
use crate::view::Framework;
use bifrost::protocol::RouteSpec;
use notify::{Event, RecursiveMode, Watcher};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::net::TcpListener;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};

pub struct DevOptions {
    pub dir: PathBuf,
    pub package: String,
    pub poll: Duration,
    pub vite_port: u16,
    pub vite_config: String,
    pub prepare_only: bool,
}

pub async fn run_dev(opts: DevOptions) -> Result<(), String> {
    let project_root = resolve_cargo_project(&opts.dir, &opts.package)?;
    let route_root = is_rust_app_router(&project_root);

    let vite_port = if opts.vite_port == 0 {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("bifrost: pick Vite development port: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("bifrost: read Vite port: {e}"))?
            .port();
        drop(listener);
        port
    } else {
        opts.vite_port
    };

    if opts.prepare_only {
        let router = if let Some(ref r_root) = route_root {
            Some(prepare_rust_app_router(&project_root, r_root, 0, 0)?)
        } else {
            None
        };
        let mut build_opts = BuildOptions {
            package: ".".to_string(),
            dir: project_root.clone(),
            development: true,
            external_development: true,
            source_maps: false,
            vite_config: opts.vite_config.clone(),
            ..Default::default()
        };
        if let Some(ref r) = router {
            build_opts.output = Some(r.output.clone());
            build_opts.route_params = r.route_params.clone();
        }
        let extra = router.as_ref().map(|r| r.rows.as_slice()).unwrap_or(&[]);
        builder::build(&build_opts, |desc| print_route_table(desc, extra)).await?;
        return Ok(());
    }

    if which("bun").is_none() {
        return Err(
            "bifrost: Bun is required for development; install it from https://bun.sh".to_string(),
        );
    }
    require_vite_installed(&project_root)?;

    let hash = Sha256::digest(project_root.to_string_lossy().as_bytes());
    let name = format!("bifrost-dev-{}", hex::encode(&hash[..8]));
    let tmp_dir = std::env::temp_dir();
    let lock_name = format!("{name}.lock");
    let lock_path = tmp_dir.join(&lock_name);
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("bifrost: open dev lock: {e}"))?;
    if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(
            "bifrost: development server is already running for this directory".to_string(),
        );
    }
    prune_stale_dev_files(&tmp_dir, &lock_name);

    let socket_dir = tmp_dir.join(format!("{name}-{}", std::process::id()));
    let _cleanup_guard = CleanupDir(socket_dir.clone());
    let socket = socket_dir.join("vite.sock");
    let dev_dir = socket_dir.join("dev");

    let mut state = DevState {
        project_root: project_root.clone(),
        route_root: route_root.clone(),
        vite_port,
        vite_config: opts.vite_config.clone(),
        socket_dir: socket_dir.clone(),
        socket,
        dev_dir,
        source_root: None,
        bridge: None,
        child: None,
    };

    state.build_and_start().await?;

    let mut last_stamp = watch_stamp(&project_root, route_root.as_deref())?;

    // Native OS file watcher (inotify/FSEvents) with fallback to polling if unavailable.
    let (fs_tx, mut fs_rx) = tokio::sync::mpsc::channel::<()>(1);
    let _watcher = start_fs_watcher(&project_root, fs_tx);
    let poll_interval = if _watcher.is_some() {
        Duration::from_secs(2)
    } else {
        opts.poll
    };
    let mut ticker = tokio::time::interval(poll_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut sigterm = signal(SignalKind::terminate())
        .map_err(|e| format!("bifrost: install SIGTERM handler: {e}"))?;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                break;
            }
            _ = sigterm.recv() => {
                break;
            }
            Some(()) = fs_rx.recv() => {
                // Coalesce burst editor save events (write + rename)
                tokio::time::sleep(Duration::from_millis(30)).await;
                while fs_rx.try_recv().is_ok() {}
                match watch_stamp(&project_root, route_root.as_deref()) {
                    Ok(current) if current != last_stamp => {
                        last_stamp = current;
                        if let Err(err) = state.build_and_start().await {
                            eprintln!("bifrost: rebuild: {err}");
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!("bifrost: watch: {err}");
                    }
                }
            }
            _ = ticker.tick() => {
                if !state.bridge_alive() {
                    eprintln!("bifrost: development bridge stopped; restarting Vite");
                    if let Err(err) = state.ensure_bridge().await {
                        eprintln!("bifrost: bridge restart: {err}");
                        continue;
                    }
                }
                if _watcher.is_none() {
                    match watch_stamp(&project_root, route_root.as_deref()) {
                        Ok(current) if current != last_stamp => {
                            last_stamp = current;
                            if let Err(err) = state.build_and_start().await {
                                eprintln!("bifrost: rebuild: {err}");
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            eprintln!("bifrost: watch: {err}");
                        }
                    }
                }
            }
        }
    }

    drop(state);
    drop(lock_file);
    Ok(())
}

struct CleanupDir(PathBuf);

impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct DevState {
    project_root: PathBuf,
    route_root: Option<PathBuf>,
    vite_port: u16,
    vite_config: String,
    socket_dir: PathBuf,
    socket: PathBuf,
    dev_dir: PathBuf,
    source_root: Option<PathBuf>,
    bridge: Option<Child>,
    child: Option<Child>,
}

impl Drop for DevState {
    fn drop(&mut self) {
        stop_process(&mut self.child);
        stop_process(&mut self.bridge);
    }
}

impl DevState {
    fn bridge_alive(&mut self) -> bool {
        let Some(ref mut proc) = self.bridge else {
            return false;
        };
        matches!(proc.try_wait(), Ok(None))
    }

    async fn ensure_bridge(&mut self) -> Result<(), String> {
        if self.bridge_alive() {
            return Ok(());
        }
        stop_process(&mut self.bridge);
        let source_root = self
            .source_root
            .clone()
            .ok_or_else(|| "bifrost: bridge state is missing".to_string())?;
        let script = self.dev_dir.join("entries").join("vite-dev.ts");
        if !script.is_file() {
            return Err(format!(
                "bifrost: development Vite bridge script missing at {}",
                script.display()
            ));
        }
        fs::create_dir_all(&self.socket_dir)
            .map_err(|e| format!("bifrost: create socket dir: {e}"))?;
        let _ = fs::remove_file(&self.socket);

        let mut cmd = Command::new("bun");
        cmd.arg("run")
            .arg(&script)
            .current_dir(&source_root)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .env("BIFROST_SOCKET", &self.socket)
            .env("BIFROST_VITE_ROOT", &source_root)
            .env("BIFROST_VITE_PORT", self.vite_port.to_string())
            .env("BIFROST_ROUTES_FILE", self.socket_dir.join("routes.json"))
            .env("BIFROST_VITE_CONFIG", &self.vite_config)
            .env("BIFROST_DEV_ENTRIES", self.dev_dir.join("entries"));
        unsafe {
            cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("bifrost: start Vite development bridge: {e}"))?;
        self.bridge = Some(child);

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if bridge_healthy(&self.socket).await {
                return Ok(());
            }
            if !self.bridge_alive() {
                return Err("bifrost: Vite development bridge exited during startup".to_string());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("bifrost: Vite development bridge did not become healthy".to_string())
    }

    async fn build_and_start(&mut self) -> Result<(), String> {
        let router: Option<AppRouter> = if let Some(ref r_root) = self.route_root {
            Some(prepare_rust_app_router(&self.project_root, r_root, 0, 0)?)
        } else {
            None
        };

        let mut build_opts = BuildOptions {
            package: ".".to_string(),
            dir: self.project_root.clone(),
            output: Some(self.dev_dir.clone()),
            development: true,
            source_maps: false,
            vite_config: self.vite_config.clone(),
            ..Default::default()
        };
        if let Some(ref r) = router {
            build_opts.route_params = r.route_params.clone();
        }
        let extra = router.as_ref().map(|r| r.rows.as_slice()).unwrap_or(&[]);
        let routes_file = self.socket_dir.join("routes.json");
        let build_result = builder::build(&build_opts, |desc| {
            print_route_table(desc, extra);
            if let Err(err) = write_routes_file(&routes_file, &desc.spec.routes) {
                eprintln!("bifrost: write development routes: {err}");
            }
        })
        .await?;

        self.source_root = Some(PathBuf::from(&build_result.describe.source_root));

        self.ensure_bridge().await?;
        stop_process(&mut self.child);

        let child_binary = match build_result.binary {
            Some(bin) => bin,
            None => cargo_build_dev_binary(&self.project_root)
                .map_err(|e| format!("bifrost: build dev app: {e}"))?,
        };

        let mut cmd = Command::new(&child_binary);
        cmd.current_dir(&self.project_root)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .env("BIFROST_DEV_DIR", &self.dev_dir)
            .env("BIFROST_VITE_PORT", self.vite_port.to_string())
            .env("BIFROST_VITE_SOCKET", &self.socket)
            .env("BIFROST_VITE_CONFIG", &self.vite_config);
        unsafe {
            cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }
        let spawned = cmd
            .spawn()
            .map_err(|e| format!("bifrost: start dev app: {e}"))?;
        self.child = Some(spawned);
        Ok(())
    }
}

fn stop_process(slot: &mut Option<Child>) {
    if let Some(mut child) = slot.take() {
        let pid = child.id() as libc::pid_t;
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
        let _ = child.wait();
    }
}

async fn bridge_healthy(socket: &Path) -> bool {
    let Ok(Ok(mut stream)) =
        tokio::time::timeout(Duration::from_millis(250), UnixStream::connect(socket)).await
    else {
        return false;
    };
    let req = b"GET /health HTTP/1.1\r\nHost: bifrost\r\nConnection: close\r\n\r\n";
    if tokio::time::timeout(Duration::from_millis(250), stream.write_all(req))
        .await
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 64];
    match tokio::time::timeout(Duration::from_millis(250), stream.read(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => {
            let line = String::from_utf8_lossy(&buf[..n]);
            line.starts_with("HTTP/1.1 200") || line.starts_with("HTTP/1.0 200")
        }
        _ => false,
    }
}

fn is_relevant_fs_event(event: &Event, root: &Path) -> bool {
    if event.kind.is_access() {
        return false;
    }
    for path in &event.paths {
        let rel = path.strip_prefix(root).unwrap_or(path);
        if rel.components().any(|c| {
            matches!(
                c.as_os_str().to_str(),
                Some(".git" | ".bifrost" | "node_modules" | "target")
            )
        }) {
            continue;
        }
        return true;
    }
    false
}

fn start_fs_watcher(
    root: &Path,
    tx: tokio::sync::mpsc::Sender<()>,
) -> Option<notify::RecommendedWatcher> {
    let root_owned = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        if let Ok(ev) = res
            && is_relevant_fs_event(&ev, &root_owned)
        {
            let _ = tx.try_send(());
        }
    })
    .ok()?;
    // Watch non-ignored top-level directories to avoid watching node_modules/target inotify descriptors.
    let _ = watcher.watch(root, RecursiveMode::NonRecursive);
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir()
                && !matches!(
                    name.to_str(),
                    Some(".git" | ".bifrost" | "node_modules" | "target")
                )
            {
                let _ = watcher.watch(&path, RecursiveMode::Recursive);
            }
        }
    }
    Some(watcher)
}

fn watch_stamp(project_root: &Path, route_root: Option<&Path>) -> Result<String, String> {
    let stamp = rust_tree_stamp(project_root)?;
    let Some(r_root) = route_root else {
        return Ok(stamp);
    };
    let frameworks = Framework::detect_all(project_root);
    let route_stamp = app_router_view_stamp(r_root, &frameworks)?;
    Ok(format!("{stamp}|{route_stamp}"))
}

fn require_vite_installed(dir: &Path) -> Result<(), String> {
    let mut cur = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    loop {
        if cur
            .join("node_modules")
            .join("vite")
            .join("package.json")
            .is_file()
        {
            return Ok(());
        }
        if !cur.pop() {
            break;
        }
    }
    Err("bifrost: Vite is not installed; run `bun install` first".to_string())
}

fn write_routes_file(path: &Path, routes: &[RouteSpec]) -> Result<(), String> {
    let data = serde_json::to_vec(routes).map_err(|e| format!("encode routes: {e}"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, data).map_err(|e| format!("write routes: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename routes: {e}"))
}

fn prune_stale_dev_files(base: &Path, current_lock: &str) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(prefix) = name_str.strip_suffix(".lock") else {
            continue;
        };
        if !prefix.starts_with("bifrost-dev-") || name_str == current_lock {
            continue;
        }
        let lock_path = base.join(name_str);
        if !claim_dev_lock(&lock_path) {
            continue;
        }
        let _ = fs::remove_file(&lock_path);
        if let Ok(all) = fs::read_dir(base) {
            for item in all.flatten() {
                if let Some(s) = item.file_name().to_str()
                    && s.starts_with(&format!("{prefix}-"))
                {
                    let _ = fs::remove_dir_all(item.path());
                }
            }
        }
    }
}

fn claim_dev_lock(path: &Path) -> bool {
    let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else {
        return false;
    };
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}
