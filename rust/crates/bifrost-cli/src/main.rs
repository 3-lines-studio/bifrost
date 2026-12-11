mod app_router;
mod builder;
mod cargo;
mod dev;
mod init;
mod navigation;
mod oci;
mod view;

use app_router::{RouteRow, is_rust_app_router, prepare_rust_app_router};
use bifrost::protocol::DescribeResult;
use builder::BuildOptions;
use cargo::{
    cargo_build_binary, cargo_build_binary_for_target, host_arch, parse_target,
    resolve_cargo_project,
};
use dev::DevOptions;
use init::InitOptions;
use oci::{OciOptions, parse_oci_copy};
use std::path::PathBuf;
use std::time::Duration;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
        std::process::exit(2);
    }
    let result = match args[1].as_str() {
        "build" => run_build(&args[2..]).await,
        "dev" => run_dev_cmd(&args[2..]).await,
        "init" => run_init_cmd(&args[2..]),
        "routes" => run_routes(&args[2..]),
        "version" => {
            println!("v{}-rust", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "help" | "-h" | "--help" => {
            usage();
            Ok(())
        }
        other => Err(format!("unknown command {other:?}")),
    };
    if let Err(err) = result {
        report_error(&err);
        std::process::exit(1);
    }
}

fn report_error(message: &str) {
    if message.starts_with("bifrost:") {
        eprintln!("{message}");
    } else {
        eprintln!("bifrost: {message}");
    }
}

fn usage() {
    eprintln!("usage: bifrost <build|dev|init|routes|version> [options]");
}

pub fn print_route_table(description: &DescribeResult, extra: &[RouteRow]) {
    println!("Bifrost routes:");
    for route in &description.spec.routes {
        if route.framework.is_empty() {
            println!("  {:<12} {:<30} {}", route.kind, route.pattern, route.view);
        } else {
            println!(
                "  {:<12} {:<30} {} ({})",
                route.kind, route.pattern, route.view, route.framework
            );
        }
    }
    for row in extra {
        println!("  {:<12} {:<30} {}", row.kind, row.pattern, row.source);
    }
}

fn split_flag(arg: &str) -> Option<(&str, Option<&str>)> {
    if !arg.starts_with('-') || arg == "-" || arg == "--" {
        return None;
    }
    let stripped = arg.trim_start_matches('-');
    if let Some((k, v)) = stripped.split_once('=') {
        Some((k, Some(v)))
    } else {
        Some((stripped, None))
    }
}

fn take_value(
    args: &[String],
    idx: &mut usize,
    inline: Option<&str>,
    name: &str,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    if *idx + 1 >= args.len() {
        return Err(format!("flag -{name} requires a value"));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

fn parse_bool_val(inline: Option<&str>) -> Result<bool, String> {
    match inline {
        None => Ok(true),
        Some("true" | "1" | "t" | "T" | "TRUE") => Ok(true),
        Some("false" | "0" | "f" | "F" | "FALSE") => Ok(false),
        Some(other) => Err(format!("invalid boolean value {other:?}")),
    }
}

async fn run_build(args: &[String]) -> Result<(), String> {
    let mut output: Option<PathBuf> = None;
    let mut bin_out: Option<PathBuf> = None;
    let mut dir = PathBuf::from(".");
    let mut static_workers: usize = 4;
    let mut render_concurrency: usize = 0;
    let mut render_queue: usize = 0;
    let mut source_maps = false;
    let mut host_bun = true;
    let mut embed_bun = false;
    let mut aot = false;
    let mut vite_config = String::new();
    let mut target = String::new();
    let mut asset_base = String::new();
    let mut export_dir: Option<PathBuf> = None;
    let mut oci_output: Option<PathBuf> = None;
    let mut oci_ref = "bifrost-app:latest".to_string();
    let mut oci_base = String::new();
    let mut oci_copies = Vec::new();
    let mut oci_envs = Vec::new();
    let mut positional = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            positional.extend_from_slice(&args[i + 1..]);
            break;
        }
        if let Some((name, inline)) = split_flag(arg) {
            match name {
                "output" => output = Some(PathBuf::from(take_value(args, &mut i, inline, name)?)),
                "o" | "bin-out" => {
                    bin_out = Some(PathBuf::from(take_value(args, &mut i, inline, name)?))
                }
                "C" => dir = PathBuf::from(take_value(args, &mut i, inline, name)?),
                "static-workers" => {
                    static_workers = take_value(args, &mut i, inline, name)?
                        .parse()
                        .map_err(|_| "invalid --static-workers".to_string())?;
                }
                "render-concurrency" => {
                    render_concurrency = take_value(args, &mut i, inline, name)?
                        .parse()
                        .map_err(|_| "invalid --render-concurrency".to_string())?;
                }
                "render-queue" => {
                    render_queue = take_value(args, &mut i, inline, name)?
                        .parse()
                        .map_err(|_| "invalid --render-queue".to_string())?;
                }
                "sourcemaps" => source_maps = parse_bool_val(inline)?,
                "host-bun" => host_bun = parse_bool_val(inline)?,
                "embed-bun" => embed_bun = parse_bool_val(inline)?,
                "aot" => aot = parse_bool_val(inline)?,
                "vite-config" => vite_config = take_value(args, &mut i, inline, name)?,
                "target" => target = take_value(args, &mut i, inline, name)?,
                "asset-base" => asset_base = take_value(args, &mut i, inline, name)?,
                "export" => {
                    export_dir = Some(PathBuf::from(take_value(args, &mut i, inline, name)?))
                }
                "oci" => oci_output = Some(PathBuf::from(take_value(args, &mut i, inline, name)?)),
                "oci-ref" => oci_ref = take_value(args, &mut i, inline, name)?,
                "oci-base" => oci_base = take_value(args, &mut i, inline, name)?,
                "oci-copy" => {
                    oci_copies.push(parse_oci_copy(&take_value(args, &mut i, inline, name)?)?);
                }
                "oci-env" => oci_envs.push(take_value(args, &mut i, inline, name)?),
                "h" | "help" => {
                    eprintln!("usage: bifrost build [options] [package]");
                    eprintln!(
                        "  -o, --bin-out <path>       Copy the built release binary to <path>"
                    );
                    eprintln!("  --output <dir>             Override built assets directory");
                    eprintln!(
                        "  --target <os/arch>         Cross-compile target (e.g. linux/amd64)"
                    );
                    eprintln!("  --embed-bun                Embed Bun runtime inside assets");
                    eprintln!("  --aot                      Compile Bun + SSR views ahead of time (requires Bun 1.5+; implies --embed-bun)");
                    eprintln!("  --export <dir>             Export static site to <dir>");
                    eprintln!("  --oci <tar>                Package into an OCI image tarball");
                    return Ok(());
                }
                other => return Err(format!("unknown build flag --{other}")),
            }
        } else {
            positional.push(arg.clone());
        }
        i += 1;
    }

    if positional.len() > 1 {
        return Err("build accepts one package path".to_string());
    }
    let package = positional
        .into_iter()
        .next()
        .unwrap_or_else(|| ".".to_string());

    let (mut target_os, mut target_arch) = parse_target(&target)?;
    if oci_output.is_some() && target_os.is_empty() {
        target_os = "linux".to_string();
        target_arch = host_arch().to_string();
    }

    let project_root = resolve_cargo_project(&dir, &package)?;
    let route_root = is_rust_app_router(&project_root);
    let effective_host_bun = host_bun && !embed_bun && !aot;

    let mut has_server_routes = false;
    let mut build_opts = BuildOptions {
        package: ".".to_string(),
        dir: project_root.clone(),
        output,
        static_workers,
        source_maps,
        host_bun: effective_host_bun,
        aot,
        vite_config,
        asset_base,
        target_os: target_os.clone(),
        target_arch: target_arch.clone(),
        export_dir: export_dir.clone(),
        ..Default::default()
    };

    let binary_path: Option<PathBuf> = if let Some(ref r_root) = route_root {
        let prepared =
            prepare_rust_app_router(&project_root, r_root, render_concurrency, render_queue)?;
        build_opts.output = Some(prepared.output.clone());
        build_opts.route_params = prepared.route_params.clone();
        build_opts.precomputed_describe = prepared.static_describe.clone();
        build_opts.precomputed_generate = prepared.static_generate.clone();
        build_opts.precomputed_props_ts = prepared.static_props_ts.clone();
        builder::build(&build_opts, |desc| {
            print_route_table(desc, &prepared.rows);
            if desc.spec.routes.iter().any(|r| r.kind == "server") {
                has_server_routes = true;
            }
        })
        .await?;
        let build_exe = export_dir.is_none() || oci_output.is_some() || bin_out.is_some();
        let scratch_oci = oci_output.is_some()
            && (oci_base.trim() == "scratch"
                || (!(has_server_routes && effective_host_bun) && oci_base.trim().is_empty()));
        if oci_output.is_some() || (build_exe && !target_os.is_empty()) {
            Some(cargo_build_binary_for_target(
                &project_root,
                true,
                &target_os,
                &target_arch,
                scratch_oci,
            )?)
        } else if build_exe {
            Some(cargo_build_binary(&project_root, true)?)
        } else {
            None
        }
    } else {
        builder::build(&build_opts, |desc| {
            print_route_table(desc, &[]);
            if desc.spec.routes.iter().any(|r| r.kind == "server") {
                has_server_routes = true;
            }
        })
        .await?;
        let scratch_oci = oci_output.is_some()
            && (oci_base.trim() == "scratch"
                || (!(has_server_routes && effective_host_bun) && oci_base.trim().is_empty()));
        if oci_output.is_some() || (bin_out.is_some() && !target_os.is_empty()) {
            Some(cargo_build_binary_for_target(
                &project_root,
                true,
                &target_os,
                &target_arch,
                scratch_oci,
            )?)
        } else if bin_out.is_some() {
            Some(cargo_build_binary(&project_root, true)?)
        } else {
            None
        }
    };

    if let Some(ref dest) = bin_out {
        let bin = binary_path
            .as_ref()
            .ok_or_else(|| "bifrost: missing compiled binary for -o/--bin-out".to_string())?;
        let resolved_dest = if dest.is_absolute() {
            dest.clone()
        } else {
            std::env::current_dir()
                .map_err(|e| format!("bifrost: cwd: {e}"))?
                .join(dest)
        };
        if let Some(parent) = resolved_dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("bifrost: create {}: {e}", parent.display()))?;
        }
        std::fs::copy(bin, &resolved_dest).map_err(|e| {
            format!(
                "bifrost: copy binary {} -> {}: {e}",
                bin.display(),
                resolved_dest.display()
            )
        })?;
        println!("Binary: {}", resolved_dest.display());
    } else if oci_output.is_none()
        && let Some(ref bin) = binary_path
    {
        println!("Binary: {}", bin.display());
    }

    if let Some(oci_path) = oci_output {
        let bin =
            binary_path.ok_or_else(|| "bifrost: missing compiled binary for --oci".to_string())?;
        oci::build_oci(OciOptions {
            output_path: oci_path,
            binary_path: bin,
            work_dir: dir,
            image_ref: oci_ref,
            target_os,
            target_arch,
            base_image: oci_base,
            needs_bun: has_server_routes && effective_host_bun,
            copy: oci_copies,
            env: oci_envs,
        })?;
    }

    println!("Bifrost build complete");
    Ok(())
}

async fn run_dev_cmd(args: &[String]) -> Result<(), String> {
    let mut dir = PathBuf::from(".");
    let mut poll = Duration::from_millis(400);
    let mut vite_port: u16 = 0;
    let mut vite_config = String::new();
    let mut prepare_only = false;
    let mut positional = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            positional.extend_from_slice(&args[i + 1..]);
            break;
        }
        if let Some((name, inline)) = split_flag(arg) {
            match name {
                "C" => dir = PathBuf::from(take_value(args, &mut i, inline, name)?),
                "poll" => poll = parse_duration(&take_value(args, &mut i, inline, name)?)?,
                "vite-port" => {
                    vite_port = take_value(args, &mut i, inline, name)?
                        .parse()
                        .map_err(|_| "invalid --vite-port".to_string())?;
                }
                "vite-config" => vite_config = take_value(args, &mut i, inline, name)?,
                "prepare-only" => prepare_only = parse_bool_val(inline)?,
                "h" | "help" => {
                    eprintln!("usage: bifrost dev [options] [package]");
                    return Ok(());
                }
                other => return Err(format!("unknown dev flag --{other}")),
            }
        } else {
            positional.push(arg.clone());
        }
        i += 1;
    }

    if positional.len() > 1 {
        return Err("dev accepts one package path".to_string());
    }
    let package = positional
        .into_iter()
        .next()
        .unwrap_or_else(|| ".".to_string());

    dev::run_dev(DevOptions {
        dir,
        package,
        poll,
        vite_port,
        vite_config,
        prepare_only,
    })
    .await
}

fn run_init_cmd(args: &[String]) -> Result<(), String> {
    let mut no_install = false;
    let mut classic = false;
    let mut lang = "rust".to_string();
    let mut framework = String::new();
    let mut positional = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            positional.extend_from_slice(&args[i + 1..]);
            break;
        }
        if let Some((name, inline)) = split_flag(arg) {
            match name {
                "no-install" => no_install = parse_bool_val(inline)?,
                "classic" => classic = parse_bool_val(inline)?,
                "lang" => lang = take_value(args, &mut i, inline, name)?,
                "framework" => framework = take_value(args, &mut i, inline, name)?,
                "h" | "help" => {
                    eprintln!(
                        "usage: bifrost init [--no-install] [--framework svelte|react|solid] <directory>"
                    );
                    return Ok(());
                }
                other => return Err(format!("unknown init flag --{other}")),
            }
        } else {
            positional.push(arg.clone());
        }
        i += 1;
    }

    if positional.len() != 1 {
        return Err(
            "usage: bifrost init [--no-install] [--framework svelte|react|solid] <directory>"
                .to_string(),
        );
    }

    init::run_init(InitOptions {
        directory: PathBuf::from(&positional[0]),
        no_install,
        classic,
        lang,
        framework,
    })
}

fn run_routes(args: &[String]) -> Result<(), String> {
    let mut dir = PathBuf::from(".");
    let mut vite_config = String::new();
    let mut positional = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            positional.extend_from_slice(&args[i + 1..]);
            break;
        }
        if let Some((name, inline)) = split_flag(arg) {
            match name {
                "C" => dir = PathBuf::from(take_value(args, &mut i, inline, name)?),
                "vite-config" => vite_config = take_value(args, &mut i, inline, name)?,
                "h" | "help" => {
                    eprintln!("usage: bifrost routes [options] [package]");
                    return Ok(());
                }
                other => return Err(format!("unknown routes flag --{other}")),
            }
        } else {
            positional.push(arg.clone());
        }
        i += 1;
    }

    if positional.len() > 1 {
        return Err("routes accepts one package path".to_string());
    }
    let package = positional
        .into_iter()
        .next()
        .unwrap_or_else(|| ".".to_string());

    let project_root = resolve_cargo_project(&dir, &package)?;
    let mut opts = BuildOptions {
        package: ".".to_string(),
        dir: project_root.clone(),
        vite_config,
        ..Default::default()
    };
    let extra = if let Some(r_root) = is_rust_app_router(&project_root) {
        let prepared = prepare_rust_app_router(&project_root, &r_root, 0, 0)?;
        opts.output = Some(prepared.output);
        opts.precomputed_describe = Some(prepared.routes_describe);
        prepared.rows
    } else {
        Vec::new()
    };
    let description = builder::describe(&opts)?;
    print_route_table(&description, &extra);
    Ok(())
}

fn parse_duration(s: &str) -> Result<Duration, String> {
    let trimmed = s.trim();
    if let Some(ms) = trimmed.strip_suffix("ms") {
        let n: u64 = ms.parse().map_err(|_| format!("invalid duration {s:?}"))?;
        return Ok(Duration::from_millis(n));
    }
    if let Some(secs) = trimmed.strip_suffix('s') {
        let n: f64 = secs
            .parse()
            .map_err(|_| format!("invalid duration {s:?}"))?;
        return Ok(Duration::from_secs_f64(n.max(0.05)));
    }
    let ms: u64 = trimmed
        .parse()
        .map_err(|_| format!("invalid duration {s:?}"))?;
    Ok(Duration::from_millis(ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_router::route_pattern;

    #[test]
    fn route_pattern_matches_go_rules() {
        assert_eq!(route_pattern(".").unwrap().0, "/{$}");
        assert_eq!(route_pattern("about").unwrap().0, "/about");
        let (pat, params) = route_pattern("posts/slug_").unwrap();
        assert_eq!(pat, "/posts/{slug}");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "slug");
        assert!(!params[0].segments);

        let (pat, params) = route_pattern("docs/path__").unwrap();
        assert_eq!(pat, "/docs/{path...}");
        assert_eq!(params.len(), 1);
        assert!(params[0].segments);

        let (pat, params) = route_pattern("marketing~/pricing").unwrap();
        assert_eq!(pat, "/pricing");
        assert!(params.is_empty());

        assert!(route_pattern("[id]").is_err());
        assert!(route_pattern("(group)").is_err());
    }

    #[test]
    fn parse_target_validates() {
        assert_eq!(parse_target("").unwrap(), (String::new(), String::new()));
        assert_eq!(
            parse_target("linux/arm64").unwrap(),
            ("linux".into(), "arm64".into())
        );
        assert!(parse_target("windows/amd64").is_err());
        assert!(parse_target("linux/386").is_err());
    }

    #[test]
    fn parse_oci_copy_validates() {
        let cp = parse_oci_copy("migrations:/app/migrations").unwrap();
        assert_eq!(cp.src, "migrations");
        assert_eq!(cp.dst, "/app/migrations");
        let cp2 = parse_oci_copy("data").unwrap();
        assert_eq!(cp2.src, "data");
        assert_eq!(cp2.dst, "");
        assert!(parse_oci_copy("").is_err());
        assert!(parse_oci_copy("a:").is_err());
    }

    #[test]
    fn prepare_rust_app_router_wires_commands_configure_builder_cache_fn_and_dynamic_middleware() {
        let tmp = std::env::temp_dir().join(format!(
            "bifrost-cli-codegen-test-{}-1",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let app = tmp.join("app");
        std::fs::create_dir_all(app.join("posts/slug_")).unwrap();
        std::fs::create_dir_all(tmp.join("commands")).unwrap();
        std::fs::write(
            tmp.join("package.json"),
            r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(app.join("page.svelte"), "<main>Home</main>\n").unwrap();
        std::fs::write(
            app.join("page.rs"),
            "pub fn cache(_req: &axum::extract::Request) -> Option<String> { Some(\"public, max-age=60\".into()) }\n",
        )
        .unwrap();
        std::fs::write(app.join("posts/slug_/page.svelte"), "<main>Post</main>\n").unwrap();
        std::fs::write(
            app.join("posts/slug_/middleware.rs"),
            "pub async fn middleware(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response { next.run(req).await }\n",
        )
        .unwrap();
        std::fs::write(
            app.join("server.rs"),
            "pub fn configure_builder(b: bifrost::Builder) -> bifrost::Builder { b }\npub fn configure(r: axum::Router) -> axum::Router { r }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("commands/mod.rs"),
            "pub async fn run(_args: &[String]) -> Result<bool, Box<dyn std::error::Error>> { Ok(false) }\n",
        )
        .unwrap();

        let prepared = prepare_rust_app_router(&tmp, &app, 0, 0).unwrap();
        assert!(prepared.output.ends_with(".bifrost/app/build"));

        let generated = std::fs::read_to_string(tmp.join(".bifrost/app/app_router.rs")).unwrap();
        let cmd_pos = generated
            .find("__bifrost_commands::run(&__bifrost_args).await?")
            .expect("commands::run call missing");
        let builder_pos = generated
            .find("bifrost::Bifrost::builder()")
            .expect("builder call missing");
        assert!(
            cmd_pos < builder_pos,
            "commands::run must execute before Bifrost::builder()"
        );
        assert!(generated.contains("if !bifrost::building() && !__bifrost_args.is_empty()"));

        let cfg_builder_pos = generated
            .find("builder = __bifrost_server::configure_builder(builder);")
            .expect("configure_builder call missing");
        let build_pos = generated
            .find("let app = builder.build().await?;")
            .expect("builder.build() call missing");
        assert!(
            cfg_builder_pos < build_pos,
            "configure_builder must run before builder.build()"
        );
        assert!(generated.contains("router = __bifrost_server::configure(router);"));
        assert!(generated.contains("builder = builder.with_cache_fn(__bifrost_page_1::cache);"));
        assert!(
            generated.contains(
                r#"bifrost::app_router::matches_scope(req.uri().path(), "/posts/{slug}")"#
            )
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn prepare_rust_app_router_supports_sync_commands_and_rejects_dual_cache() {
        let tmp = std::env::temp_dir().join(format!(
            "bifrost-cli-codegen-test-{}-2",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let app = tmp.join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(
            tmp.join("package.json"),
            r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(app.join("page.svelte"), "<main>Home</main>\n").unwrap();
        std::fs::write(
            tmp.join("commands.rs"),
            "pub fn run(_args: &[String]) -> Result<bool, Box<dyn std::error::Error>> { Ok(true) }\n",
        )
        .unwrap();

        prepare_rust_app_router(&tmp, &app, 0, 0).unwrap();
        let generated = std::fs::read_to_string(tmp.join(".bifrost/app/app_router.rs")).unwrap();
        assert!(generated.contains("if __bifrost_commands::run(&__bifrost_args)? {"));
        assert!(!generated.contains("__bifrost_commands::run(&__bifrost_args).await?"));

        // Exporting both CACHE const and cache() fn must fail clearly
        std::fs::write(
            app.join("page.rs"),
            "pub const CACHE: &str = \"public\";\npub fn cache(_req: &axum::extract::Request) -> Option<String> { None }\n",
        )
        .unwrap();
        let err = prepare_rust_app_router(&tmp, &app, 0, 0).unwrap_err();
        assert!(err.contains("exports both CACHE and cache()"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn prepare_rust_app_router_wires_ctx_loaders_and_static_fast_path() {
        let tmp = std::env::temp_dir().join(format!(
            "bifrost-cli-codegen-test-{}-3",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let app = tmp.join("app");
        std::fs::create_dir_all(app.join("about")).unwrap();
        std::fs::write(
            tmp.join("package.json"),
            r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(app.join("page.svelte"), "<main>Home</main>\n").unwrap();
        std::fs::write(
            app.join("page.rs"),
            "use bifrost::prelude::*;\n#[derive(Serialize)]\npub struct Props { pub name: String }\npub fn load(ctx: Ctx) -> LoaderResult<Props> { Ok(Props { name: ctx.query(\"name\").unwrap_or_default().into() }) }\n",
        )
        .unwrap();
        std::fs::write(app.join("about/page.svelte"), "<main>About</main>\n").unwrap();
        std::fs::write(app.join("about/page.rs"), "pub const MODE: &str = \"static\";\n")
            .unwrap();

        let prepared = prepare_rust_app_router(&tmp, &app, 0, 0).unwrap();
        assert!(
            prepared.static_describe.is_some(),
            "simple app router should precompute describe without debug cargo build"
        );
        let generated_pages = prepared
            .static_generate
            .as_ref()
            .expect("simple static route should precompute generate");
        assert_eq!(generated_pages.pages.len(), 1);
        assert_eq!(generated_pages.pages[0].path, "/about");

        let generated = std::fs::read_to_string(tmp.join(".bifrost/app/app_router.rs")).unwrap();
        assert!(generated.contains("bifrost::run(async {"));
        assert!(generated.contains("use bifrost::include_dir;"));
        assert!(generated.contains("let page_ctx = bifrost::Ctx::from_request(&req, extracted_params);"));
        assert!(generated.contains("__bifrost_page_1::load(page_ctx);"));
        assert!(!generated.contains("__bifrost_page_1::load(page_ctx).await"));

        // Co-located form action in page.rs wires POST on the same route
        std::fs::write(
            app.join("page.rs"),
            "use bifrost::prelude::*;\n#[derive(Serialize)]\npub struct Props { pub name: String }\npub fn load(ctx: Ctx) -> LoaderResult<Props> { Ok(Props { name: ctx.query(\"name\").unwrap_or_default().into() }) }\npub async fn action(_ctx: Ctx) -> impl IntoResponse { Redirect::to(\"/\") }\n",
        )
        .unwrap();
        let prepared2 = prepare_rust_app_router(&tmp, &app, 0, 0).unwrap();
        assert!(
            prepared2
                .rows
                .iter()
                .any(|r| r.kind == "action" && r.pattern == "POST /{$}")
        );
        let generated2 = std::fs::read_to_string(tmp.join(".bifrost/app/app_router.rs")).unwrap();
        assert!(
            generated2.contains(".route(\"/\", bifrost::axum::routing::post(__bifrost_page_1::action))")
        );

        // Conflicting post in route.rs must be rejected clearly
        std::fs::write(app.join("route.rs"), "pub async fn post() -> &'static str { \"ok\" }\n")
            .unwrap();
        let conflict = prepare_rust_app_router(&tmp, &app, 0, 0).unwrap_err();
        assert!(conflict.contains("conflicts with action()"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn prepare_rust_app_router_mixes_react_and_svelte_pages() {
        let tmp = std::env::temp_dir().join(format!(
            "bifrost-cli-mixed-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let app = tmp.join("app");
        std::fs::create_dir_all(app.join("about")).unwrap();
        std::fs::write(
            tmp.join("package.json"),
            r#"{"dependencies":{"react":"19.2.4","react-dom":"19.2.4","svelte":"^5.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(
            app.join("layout.tsx"),
            "export const metadata = { title: \"React Shell\" };\nexport default function Layout({ children }: any) { return <div>{children}</div> }\n",
        )
        .unwrap();
        std::fs::write(
            app.join("page.tsx"),
            "export default function Page() { return <h1>React Home</h1> }\n",
        )
        .unwrap();
        std::fs::write(
            app.join("layout.svelte"),
            "<script module>\nexport const metadata = { title: \"Svelte Shell\" };\n</script>\n<script>let { children } = $props();</script><main>{@render children()}</main>\n",
        )
        .unwrap();
        std::fs::write(app.join("about/page.svelte"), "<h1>Svelte About</h1>\n").unwrap();

        let prepared = prepare_rust_app_router(&tmp, &app, 0, 0).unwrap();
        let describe = prepared.static_describe.expect("precomputed describe");
        assert_eq!(describe.spec.framework, "react");
        let about_spec = describe
            .spec
            .routes
            .iter()
            .find(|r| r.pattern == "/about")
            .unwrap();
        assert_eq!(about_spec.framework, "svelte");
        let home_spec = describe
            .spec
            .routes
            .iter()
            .find(|r| r.pattern == "/{$}")
            .unwrap();
        assert!(home_spec.framework.is_empty());

        let generated = std::fs::read_to_string(tmp.join(".bifrost/app/app_router.rs")).unwrap();
        assert!(generated.contains(".framework(\"react\")"));
        assert!(generated.contains(".with_framework(\"svelte\")"));

        assert!(tmp.join(".bifrost/views/metadata.tsx").exists());
        assert!(tmp.join(".bifrost/views/metadata.ts").exists());

        let react_view = std::fs::read_to_string(tmp.join(&home_spec.view)).unwrap();
        assert!(react_view.contains("layout.tsx") && !react_view.contains("layout.svelte"));
        let svelte_view = std::fs::read_to_string(tmp.join(&about_spec.view)).unwrap();
        assert!(svelte_view.contains("layout.svelte") && !svelte_view.contains("layout.tsx"));

        // Duplicate page.tsx + page.svelte in same dir must fail clearly
        std::fs::write(
            app.join("about/page.tsx"),
            "export default function Page() { return null }\n",
        )
        .unwrap();
        let dup = prepare_rust_app_router(&tmp, &app, 0, 0).unwrap_err();
        assert!(dup.contains("duplicate route"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn prepare_rust_app_router_joins_layout_and_page_loaders_concurrently() {
        let tmp = std::env::temp_dir().join(format!(
            "bifrost-cli-join-loaders-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let app = tmp.join("app");
        std::fs::create_dir_all(app.join("blog")).unwrap();
        std::fs::write(
            tmp.join("package.json"),
            r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(
            app.join("layout.rs"),
            "use bifrost::prelude::*;\npub async fn load(_ctx: Ctx) -> LoaderResult<serde_json::Value> { Ok(serde_json::json!({\"site\":\"bifrost\"})) }\n",
        )
        .unwrap();
        std::fs::write(
            app.join("blog/layout.rs"),
            "use bifrost::prelude::*;\npub async fn load(_ctx: Ctx) -> LoaderResult<serde_json::Value> { Ok(serde_json::json!({\"section\":\"blog\"})) }\n",
        )
        .unwrap();
        std::fs::write(
            app.join("blog/page.rs"),
            "use bifrost::prelude::*;\npub async fn load(_ctx: Ctx) -> LoaderResult<serde_json::Value> { Ok(serde_json::json!({\"title\":\"hello\"})) }\n",
        )
        .unwrap();
        std::fs::write(app.join("blog/page.svelte"), "<h1>Blog</h1>\n").unwrap();

        prepare_rust_app_router(&tmp, &app, 0, 0).unwrap();
        let generated = std::fs::read_to_string(tmp.join(".bifrost/app/app_router.rs")).unwrap();
        assert!(
            generated.contains("bifrost::tokio::join!(__bifrost_lay_fut_0, __bifrost_lay_fut_1, __bifrost_page_fut)"),
            "expected concurrent tokio::join! for 2 layouts + page, got:\n{generated}"
        );
        // Deterministic merge order: outermost -> innermost -> page
        let idx0 = generated.find("acc.merge(__bifrost_lay_res_0)").unwrap();
        let idx1 = generated.find("acc.merge(__bifrost_lay_res_1)").unwrap();
        let idxp = generated.find("acc.merge(__bifrost_page_res)").unwrap();
        assert!(idx0 < idx1 && idx1 < idxp);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
