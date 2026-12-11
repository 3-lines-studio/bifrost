use crate::cargo::{
    bun_compile_target, cargo_build_binary, cargo_build_dev_binary, ensure_embed_placeholder,
    resolve_cargo_project, run_binary_phase, which,
};
use crate::navigation::{
    ClientRoute, client_routes, navigation_file, path_to_slash, used_frameworks, write_navigation,
};
use crate::view::{Framework, js_quote, package_version};
use bifrost::dochtml::{Shell, escape_script_json, normalize_asset_base};
use bifrost::protocol::{
    self, AssetSet, BuiltRoute, BuiltView, DescribeResult, Document, EncodedFile, FileRef,
    GenerateResult, GeneratedPage, Manifest, PublicAsset, RouteSpec, RuntimeLimits, SCHEMA,
    ServerAssets, Toolchain,
};
use bifrost::renderer::{BunIpcRenderer, RenderOutput, RenderRequest, Renderer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const RUNTIME_SOURCE: &str = include_str!("../../../../internal/renderproc/runtime.ts");
pub const DEV_RUNTIME_SOURCE: &str = include_str!("../../../../internal/renderproc/dev_runtime.ts");
pub const VITE_RUNNER_SOURCE: &str = include_str!("../../../../internal/builder/vite_runner.ts");
pub const COMPRESS_SOURCE: &str = include_str!("../../../../internal/builder/compress.ts");

pub struct BuildOptions {
    pub package: String,
    pub dir: PathBuf,
    pub output: Option<PathBuf>,
    pub development: bool,
    pub external_development: bool,
    pub static_workers: usize,
    pub source_maps: bool,
    pub host_bun: bool,
    pub aot: bool,
    pub vite_config: String,
    pub asset_base: String,
    pub target_os: String,
    pub target_arch: String,
    pub export_dir: Option<PathBuf>,
    pub route_params: HashMap<String, Vec<String>>,
    pub version: String,
    pub precomputed_describe: Option<DescribeResult>,
    pub precomputed_generate: Option<GenerateResult>,
    pub precomputed_props_ts: HashMap<String, String>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            package: ".".to_string(),
            dir: PathBuf::from("."),
            output: None,
            development: false,
            external_development: false,
            static_workers: 4,
            source_maps: false,
            host_bun: true,
            aot: false,
            vite_config: String::new(),
            asset_base: String::new(),
            target_os: String::new(),
            target_arch: String::new(),
            export_dir: None,
            route_params: HashMap::new(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            precomputed_describe: None,
            precomputed_generate: None,
            precomputed_props_ts: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ViewPlan {
    pub navigation: bool,
    pub id: String,
    pub source: String,
    pub mode: String,
    pub framework: Framework,
    pub client_file: PathBuf,
    pub server_file: Option<PathBuf>,
}

pub struct BuildResult {
    pub describe: DescribeResult,
    #[allow(dead_code)]
    pub output: PathBuf,
    pub binary: Option<PathBuf>,
}

pub fn describe(options: &BuildOptions) -> Result<DescribeResult, String> {
    if let Some(ref pre) = options.precomputed_describe {
        return Ok(pre.clone());
    }
    let crate_dir = resolve_cargo_project(&options.dir, &options.package)?;
    let output = resolve_output(&crate_dir, options.output.as_deref());
    ensure_embed_placeholder(&output)?;
    let binary = if options.development {
        cargo_build_dev_binary(&crate_dir)?
    } else {
        cargo_build_binary(&crate_dir, false)?
    };
    run_binary_phase(&binary, &crate_dir, "describe")
}

pub async fn build<F>(options: &BuildOptions, mut on_describe: F) -> Result<BuildResult, String>
where
    F: FnMut(&DescribeResult),
{
    let crate_dir = resolve_cargo_project(&options.dir, &options.package)?;
    let output = resolve_output(&crate_dir, options.output.as_deref());
    ensure_embed_placeholder(&output)?;

    let need_binary = options.precomputed_describe.is_none()
        || (!options.external_development && options.precomputed_generate.is_none());
    let binary = if need_binary {
        Some(if options.development {
            cargo_build_dev_binary(&crate_dir)?
        } else {
            cargo_build_binary(&crate_dir, false)?
        })
    } else {
        None
    };

    let describe: DescribeResult = if let Some(ref pre) = options.precomputed_describe {
        // Still emit bifrost.d.ts with statically extracted props types when skipping the describe binary.
        let source_root = Path::new(&pre.source_root);
        let _ = bifrost::typegen::write_types(
            source_root,
            &pre.spec.routes,
            &options.precomputed_props_ts,
        );
        pre.clone()
    } else {
        run_binary_phase(binary.as_ref().unwrap(), &crate_dir, "describe")?
    };
    on_describe(&describe);

    let generated = if options.external_development {
        if !options.development {
            return Err("bifrost: external development requires development mode".to_string());
        }
        for route in &describe.spec.routes {
            if route.kind != "client" {
                return Err(format!(
                    "bifrost: external Vite development requires Client routes; route {:?} is {}",
                    route.pattern, route.kind
                ));
            }
        }
        GenerateResult {
            spec_hash: describe.spec_hash.clone(),
            limits: describe.limits,
            pages: Vec::new(),
        }
    } else if let Some(ref pre) = options.precomputed_generate {
        pre.clone()
    } else {
        let gen_result: GenerateResult =
            run_binary_phase(binary.as_ref().unwrap(), &crate_dir, "generate")?;
        if gen_result.spec_hash != describe.spec_hash {
            return Err(format!(
                "bifrost: app declarations changed between describe and generate phases: {} != {}",
                describe.spec_hash, gen_result.spec_hash
            ));
        }
        if gen_result.limits != describe.limits {
            return Err(
                "bifrost: app limits changed between describe and generate phases".to_string(),
            );
        }
        gen_result
    };

    let output_parent = output.parent().unwrap_or(&crate_dir);
    fs::create_dir_all(output_parent)
        .map_err(|e| format!("bifrost: create {}: {e}", output_parent.display()))?;
    let temporary = make_temp_dir(output_parent, ".bifrost-build-")?;
    let build_res = run_build_in_staging(options, &describe, &generated, &output, &temporary).await;

    if build_res.is_err() {
        let _ = fs::remove_dir_all(&temporary);
    }
    build_res?;

    Ok(BuildResult {
        describe,
        output,
        binary,
    })
}

async fn run_build_in_staging(
    options: &BuildOptions,
    describe: &DescribeResult,
    generated: &GenerateResult,
    output: &Path,
    temporary: &Path,
) -> Result<(), String> {
    fs::write(
        temporary.join("embed.placeholder"),
        "generated by bifrost\n",
    )
    .map_err(|e| format!("bifrost: write embed.placeholder: {e}"))?;
    for dir in ["entries", "dist", "ssr", "pages", "runtime", "public"] {
        fs::create_dir_all(temporary.join(dir))
            .map_err(|e| format!("bifrost: create {dir}: {e}"))?;
    }

    let build_id = if options.development && !options.external_development {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        digest_str(&nanos.to_string())
    } else {
        String::new()
    };

    let fw = Framework::for_name(&describe.spec.framework)?;
    let (plans, route_views, client_routes) =
        plan_views(describe, temporary, &options.route_params, fw)?;
    let source_root = Path::new(&describe.source_root);

    write_entries(
        source_root,
        temporary,
        &plans,
        &client_routes,
        &build_id,
        fw,
    )?;
    if options.development && !options.external_development {
        fs::write(
            temporary.join("entries").join("vite-dev.ts"),
            DEV_RUNTIME_SOURCE,
        )
        .map_err(|e| format!("bifrost: write vite-dev.ts: {e}"))?;
    }

    let mut asset_base = normalize_asset_base(&options.asset_base).map_err(|e| e.to_string())?;
    if options.development {
        asset_base.clear();
    }

    if !options.external_development {
        build_frontend(
            describe,
            temporary,
            &plans,
            options.source_maps,
            &options.vite_config,
            &asset_base,
            options.development,
        )?;
    }

    let needs_render = describe.spec.routes.iter().any(|r| r.kind == "static");
    let needs_production_runtime = describe.spec.routes.iter().any(|r| r.kind == "server");
    let build_render = needs_render && !options.development;
    let embed_runtime = needs_production_runtime && !options.development;
    let embed_script = embed_runtime && options.host_bun && !options.aot;

    let mut runtime_ref: Option<FileRef> = None;
    let mut runtime_kind = String::new();

    let (mut views, client_files) = if options.external_development {
        collect_external_dev_views(temporary, &plans, fw)?
    } else {
        collect_built_views(temporary, &plans, options.development, fw)?
    };

    let static_workers = options.static_workers.max(1);
    let routes = build_routes(
        temporary,
        &describe.spec,
        &generated.pages,
        &route_views,
        &views,
        build_render,
        options.development,
        static_workers,
        describe.limits,
        fw,
        &asset_base,
    )
    .await?;

    if !options.development {
        prune_build_only_server_artifacts(temporary, &routes, &mut views)?;
    }

    if embed_runtime && !embed_script {
        if options.aot {
            let entries = collect_server_entry_paths(&views);
            runtime_ref = Some(build_aot_runtime(
                source_root,
                temporary,
                &options.target_os,
                &options.target_arch,
                &entries,
            )?);
            runtime_kind = "aot".to_string();
            prune_aot_embedded_server_artifacts(temporary, &mut views)?;
        } else {
            runtime_ref = Some(build_runtime(
                source_root,
                temporary,
                &options.target_os,
                &options.target_arch,
            )?);
        }
    }

    if embed_script {
        runtime_ref = Some(write_runtime_script(temporary)?);
        runtime_kind = "bun".to_string();
    }
    if !embed_runtime {
        let _ = fs::remove_dir_all(temporary.join("runtime"));
    }

    let encoded = if !options.development && !options.external_development {
        let mut refs = client_files.clone();
        for route in &routes {
            for doc in &route.documents {
                refs.push(doc.file.clone());
            }
        }
        let prune_raw = options.export_dir.is_none();
        compress_artifacts(temporary, &refs, prune_raw)?
    } else {
        Vec::new()
    };

    let public = copy_public(source_root, temporary)?;
    validate_public_ownership(&describe.spec, &public)?;

    let bun_exe = bun_bin();
    let bun_version = command_output(source_root, &bun_exe, &["--version"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let vite_version = package_version(source_root, "vite");
    let view_toolchain = fw.toolchain(source_root)?;
    let used = used_frameworks(&plans, fw);
    let mut extra_views = BTreeMap::new();
    if used.len() > 1 {
        for item in used {
            let tc = item.toolchain(source_root)?;
            extra_views.insert(tc.name.to_string(), tc.version);
        }
    }
    let bifrost_version = if options.version.is_empty() {
        "devel".to_string()
    } else {
        options.version.clone()
    };

    if bun_version.is_empty() {
        return Err("bifrost: cannot determine Bun version".to_string());
    }
    if !supported_bun_version(&bun_version) {
        return Err(format!(
            "bifrost: unsupported Bun version {bun_version:?}; V1 requires Bun 1.3 or newer"
        ));
    }
    if vite_version.is_empty() || !supported_vite_version(&vite_version) {
        return Err(format!(
            "bifrost: unsupported Vite version {vite_version:?}; Bifrost requires Vite 8"
        ));
    }

    let mut manifest = Manifest {
        schema: SCHEMA,
        spec_hash: describe.spec_hash.clone(),
        build_id,
        toolchain: Toolchain {
            bifrost: bifrost_version,
            bun: bun_version,
            vite: vite_version,
            view: view_toolchain.name.to_string(),
            view_version: view_toolchain.version,
            views: extra_views,
        },
        runtime: runtime_ref,
        runtime_kind,
        asset_base,
        views,
        routes,
        client_files,
        public,
        encoded,
    };

    if manifest.build_id.is_empty() {
        let canonical =
            serde_json::to_vec(&manifest).map_err(|e| format!("bifrost: encode manifest: {e}"))?;
        manifest.build_id = digest_bytes(&canonical);
    }

    // Stamp build_id into embed.placeholder so rustc's include_dir! tracks asset
    // rebuilds automatically without requiring a build.rs script.
    fs::write(
        temporary.join("embed.placeholder"),
        format!("{}\n", manifest.build_id),
    )
    .map_err(|e| format!("bifrost: write embed.placeholder: {e}"))?;

    let mut manifest_data = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("bifrost: encode manifest: {e}"))?;
    manifest_data.push(b'\n');
    fs::write(temporary.join("manifest.json"), &manifest_data)
        .map_err(|e| format!("bifrost: write manifest.json: {e}"))?;

    if options.external_development {
        let current = fs::read(output.join("manifest.json")).ok();
        let mut refs = manifest.client_files.clone();
        for asset in &manifest.public {
            refs.push(asset.file.clone());
        }
        if current.as_deref() == Some(manifest_data.as_slice()) && file_refs_match(output, &refs) {
            let _ = fs::remove_dir_all(temporary);
            return Ok(());
        }
    }

    if !options.development {
        let _ = fs::remove_dir_all(temporary.join("entries"));
    }

    atomic_replace_dir(temporary, output)?;

    if let Some(ref export_dir) = options.export_dir {
        export_static(output, export_dir)?;
    }
    Ok(())
}

fn resolve_output(crate_dir: &Path, output: Option<&Path>) -> PathBuf {
    match output {
        None => crate_dir.join(".bifrost"),
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => crate_dir.join(p),
    }
}

type PlannedViews = (Vec<ViewPlan>, HashMap<String, String>, Vec<ClientRoute>);

fn plan_views(
    describe: &DescribeResult,
    output: &Path,
    route_params: &HashMap<String, Vec<String>>,
    fw: Framework,
) -> Result<PlannedViews, String> {
    let mut by_key: BTreeMap<String, ViewPlan> = BTreeMap::new();
    let mut route_views = HashMap::with_capacity(describe.spec.routes.len());
    let mut navigation_views = HashMap::with_capacity(describe.spec.routes.len());

    for route in &describe.spec.routes {
        let route_fw = if route.framework.is_empty() {
            fw
        } else {
            Framework::for_name(&route.framework)?
        };
        let mode = if route.kind == "client" {
            "mount"
        } else {
            "hydrate"
        };
        let mut key = format!("{}\0{mode}", route.view);
        if route.navigation {
            key.push_str("\0navigation");
        }
        if route_fw != fw {
            key.push('\0');
            key.push_str(route_fw.name());
        }
        let id = digest_str(&key);
        let (client_name, server_name) = route_fw.entry_files(&id);
        let entries = output.join("entries");
        let plan = ViewPlan {
            navigation: route.navigation,
            id: id.clone(),
            source: route.view.clone(),
            mode: mode.to_string(),
            framework: route_fw,
            client_file: entries.join(client_name),
            server_file: if mode == "hydrate" {
                Some(entries.join(server_name))
            } else {
                None
            },
        };
        by_key.insert(id.clone(), plan);
        route_views.insert(route.pattern.clone(), id.clone());
        if route.navigation {
            navigation_views.insert(route.pattern.clone(), id);
        }
    }

    let plans: Vec<ViewPlan> = by_key.into_values().collect();
    let client = client_routes(&navigation_views, route_params);
    Ok((plans, route_views, client))
}

fn write_entries(
    source_root: &Path,
    output: &Path,
    plans: &[ViewPlan],
    routes: &[ClientRoute],
    build_id: &str,
    fw: Framework,
) -> Result<(), String> {
    write_navigation(source_root, output, plans, routes, fw)?;
    let multi = used_frameworks(plans, fw).len() > 1;
    for plan in plans {
        let plan_fw = plan.framework;
        let source = resolve_source_file(source_root, &plan.source)?;
        let quoted = js_quote(&path_to_slash(&source));
        let mut client = if plan.navigation {
            let nav_file = navigation_file(plan_fw, multi);
            format!(
                "import * as page from {quoted};\nimport {{ start }} from './{nav_file}';\nstart(page);\n"
            )
        } else if plan.mode == "mount" {
            plan_fw.mount_entry(&quoted)
        } else {
            plan_fw.hydrate_entry(&quoted)
        };
        if !build_id.is_empty() {
            client.push_str(&format!(
                "const bifrostBuild={};async function bifrostPoll(){{try{{const r=await fetch('/_bifrost/build-id?wait='+bifrostBuild,{{cache:'no-store'}});if(r.ok){{if((await r.text())!==bifrostBuild){{location.reload();return;}}setTimeout(bifrostPoll,0);}}else{{setTimeout(bifrostPoll,500);}}}}catch{{setTimeout(bifrostPoll,500);}}}}bifrostPoll();\n",
                js_quote(build_id)
            ));
        }
        fs::write(&plan.client_file, client)
            .map_err(|e| format!("bifrost: write {}: {e}", plan.client_file.display()))?;
        if let Some(ref server_file) = plan.server_file {
            let server = plan_fw.server_entry(&quoted);
            fs::write(server_file, server)
                .map_err(|e| format!("bifrost: write {}: {e}", server_file.display()))?;
        }
    }
    Ok(())
}

pub fn resolve_source_file(source_root: &Path, source_path: &str) -> Result<PathBuf, String> {
    let resolved_root =
        fs::canonicalize(source_root).map_err(|e| format!("bifrost: resolve source root: {e}"))?;
    let candidate = source_root.join(source_path);
    let resolved_source = fs::canonicalize(&candidate)
        .map_err(|e| format!("bifrost: resolve view {source_path:?}: {e}"))?;
    if !resolved_source.starts_with(&resolved_root) {
        return Err(format!(
            "bifrost: view {source_path:?} escapes source root through a symlink"
        ));
    }
    Ok(resolved_source)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ViteTargetRequest {
    entries: BTreeMap<String, String>,
    out_dir: String,
    manifest: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ViteBuildRequest {
    root: String,
    source_maps: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    config_file: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    asset_base: String,
    routes: Vec<RouteSpec>,
    client: ViteTargetRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<ViteTargetRequest>,
}

fn build_frontend(
    describe: &DescribeResult,
    output: &Path,
    plans: &[ViewPlan],
    source_maps: bool,
    vite_config: &str,
    asset_base: &str,
    development: bool,
) -> Result<(), String> {
    if plans.is_empty() {
        return Ok(());
    }
    let mut client_entries = BTreeMap::new();
    let mut server_entries = BTreeMap::new();
    for plan in plans {
        client_entries.insert(
            format!("{}-client", plan.id),
            path_to_slash(&plan.client_file),
        );
        if !development && let Some(ref sf) = plan.server_file {
            server_entries.insert(format!("{}-server", plan.id), path_to_slash(sf));
        }
    }
    let req = ViteBuildRequest {
        root: describe.source_root.clone(),
        source_maps,
        config_file: vite_config.to_string(),
        asset_base: asset_base.to_string(),
        routes: describe.spec.routes.clone(),
        client: ViteTargetRequest {
            entries: client_entries,
            out_dir: output.join("dist").to_string_lossy().into_owned(),
            manifest: "client-manifest.json".to_string(),
        },
        server: if !development && !server_entries.is_empty() {
            Some(ViteTargetRequest {
                entries: server_entries,
                out_dir: output.join("ssr").to_string_lossy().into_owned(),
                manifest: "server-manifest.json".to_string(),
            })
        } else {
            None
        },
    };
    let data =
        serde_json::to_vec(&req).map_err(|e| format!("bifrost: encode vite request: {e}"))?;
    let runner = output.join("entries").join("vite-runner.ts");
    fs::write(&runner, VITE_RUNNER_SOURCE)
        .map_err(|e| format!("bifrost: write vite-runner.ts: {e}"))?;

    let mut child = Command::new("bun")
        .arg("run")
        .arg(&runner)
        .current_dir(&describe.source_root)
        .env("BIFROST", "1")
        .env("BIFROST_BUILD", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("bifrost: start bun vite runner: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&data)
            .map_err(|e| format!("bifrost: write vite runner stdin: {e}"))?;
    }
    let status = child
        .wait()
        .map_err(|e| format!("bifrost: wait vite runner: {e}"))?;
    if !status.success() {
        return Err(format!("bifrost: vite build failed ({status})"));
    }
    Ok(())
}

fn write_runtime_script(output: &Path) -> Result<FileRef, String> {
    let runtime_dir = output.join("runtime");
    if runtime_dir.exists() {
        fs::remove_dir_all(&runtime_dir).map_err(|e| format!("bifrost: clean runtime dir: {e}"))?;
    }
    fs::create_dir_all(&runtime_dir).map_err(|e| format!("bifrost: create runtime dir: {e}"))?;
    let dest = runtime_dir.join("bifrost-runtime.ts");
    fs::write(&dest, RUNTIME_SOURCE)
        .map_err(|e| format!("bifrost: write bifrost-runtime.ts: {e}"))?;
    file_ref(output, &dest)
}

fn bun_bin() -> String {
    std::env::var("BIFROST_BUN")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "bun".to_string())
}

fn build_runtime(
    source_root: &Path,
    output: &Path,
    target_os: &str,
    target_arch: &str,
) -> Result<FileRef, String> {
    let source = output.join("entries").join("runtime.ts");
    fs::write(&source, RUNTIME_SOURCE).map_err(|e| format!("bifrost: write runtime.ts: {e}"))?;
    let dest = output.join("runtime").join("bifrost-renderer");
    let mut args = vec![
        "build".to_string(),
        source.to_string_lossy().into_owned(),
        "--compile".to_string(),
        "--minify".to_string(),
    ];
    let target = bun_compile_target(target_os, target_arch);
    if !target.is_empty() {
        args.push(format!("--target={target}"));
    }
    args.push("--outfile".to_string());
    args.push(dest.to_string_lossy().into_owned());

    let bun = bun_bin();
    let status = Command::new(&bun)
        .args(&args)
        .current_dir(source_root)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("bifrost: run {bun} build --compile: {e}"))?;
    if !status.success() {
        return Err(format!("bifrost: bun build --compile failed ({status})"));
    }
    file_ref(output, &dest)
}

fn collect_server_entry_paths(views: &[BuiltView]) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for view in views {
        let Some(ref server) = view.server else {
            continue;
        };
        if server.entry.path.is_empty() {
            continue;
        }
        let slash = server.entry.path.replace('\\', "/");
        if seen.insert(slash.clone()) {
            entries.push(slash);
        }
    }
    entries.sort();
    entries
}

fn generate_aot_runtime_source(
    base_runtime: &str,
    server_entries: &[String],
) -> Result<String, String> {
    const URL_IMPORT: &str =
        "import { pathToFileURL } from \"node:url\";\nimport path from \"node:path\";\n";
    const DYN_IMPORT: &str = "    const absolute = path.resolve(input.entry);\n    let module = modules.get(absolute);\n    if (!module) {\n      module = await import(pathToFileURL(absolute).href);\n      modules.set(absolute, module);\n    }";
    const MOD_CACHE: &str = "const modules = new Map<string, any>();\n";

    if !base_runtime.contains(URL_IMPORT)
        || !base_runtime.contains(DYN_IMPORT)
        || !base_runtime.contains(MOD_CACHE)
    {
        return Err(
            "bifrost: internal runtime.ts template is incompatible with AOT static import generation"
                .to_string(),
        );
    }

    let mut basename_counts: HashMap<&str, usize> = HashMap::new();
    for entry in server_entries {
        let base = entry.rsplit('/').next().unwrap_or(entry.as_str());
        *basename_counts.entry(base).or_insert(0) += 1;
    }

    let mut imports = String::new();
    let mut map_entries = String::new();
    for (i, entry) in server_entries.iter().enumerate() {
        let trimmed = entry.strip_prefix("./").unwrap_or(entry.as_str());
        let rel_import = format!("../{trimmed}");
        let quoted_import = js_quote(&rel_import);
        let quoted_key = js_quote(entry);
        imports.push_str(&format!("import * as m_{i} from {quoted_import};\n"));
        map_entries.push_str(&format!("  [{quoted_key}, m_{i}],\n"));
        let base = entry.rsplit('/').next().unwrap_or(entry.as_str());
        if base != entry.as_str() && basename_counts.get(base).copied().unwrap_or(0) == 1 {
            let quoted_base = js_quote(base);
            map_entries.push_str(&format!("  [{quoted_base}, m_{i}],\n"));
        }
    }

    let static_lookup = r#"    const normalized = input.entry.replaceAll("\\", "/");
    const marker = "/ssr/";
    const markerIdx = normalized.lastIndexOf(marker);
    const key = markerIdx >= 0 ? normalized.slice(markerIdx + 1) : normalized;
    const slashIdx = normalized.lastIndexOf("/");
    const base = slashIdx >= 0 ? normalized.slice(slashIdx + 1) : normalized;
    const module = staticModules.get(key) ?? staticModules.get(base);
    if (!module) {
      throw new Error(`module ${input.entry} not found in AOT bundle`);
    }"#;

    let body = base_runtime
        .replacen(URL_IMPORT, "", 1)
        .replacen(DYN_IMPORT, static_lookup, 1)
        .replacen(MOD_CACHE, "", 1);

    let mut out = String::with_capacity(imports.len() + map_entries.len() + body.len() + 128);
    out.push_str(&imports);
    out.push_str("\nconst staticModules = new Map<string, { render?: (...args: any[]) => any }>([\n");
    out.push_str(&map_entries);
    out.push_str("]);\n\n");
    out.push_str(&body);
    Ok(out)
}

fn build_aot_runtime(
    source_root: &Path,
    output: &Path,
    target_os: &str,
    target_arch: &str,
    server_entries: &[String],
) -> Result<FileRef, String> {
    let generated = generate_aot_runtime_source(RUNTIME_SOURCE, server_entries)?;
    let source = output.join("entries").join("runtime.ts");
    fs::write(&source, generated).map_err(|e| format!("bifrost: write AOT runtime.ts: {e}"))?;
    let dest = output.join("runtime").join("bifrost-renderer");
    let mut args = vec![
        "build".to_string(),
        source.to_string_lossy().into_owned(),
        "--compile".to_string(),
        "--minify".to_string(),
        "--aot".to_string(),
        "--trim".to_string(),
    ];
    let target = bun_compile_target(target_os, target_arch);
    if !target.is_empty() {
        args.push(format!("--target={target}"));
    }
    args.push("--outfile".to_string());
    args.push(dest.to_string_lossy().into_owned());

    let bun = bun_bin();
    let status = Command::new(&bun)
        .args(&args)
        .current_dir(source_root)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("bifrost: run {bun} build --compile --aot: {e}"))?;
    if !status.success() {
        return Err(format!(
            "bifrost: bun build --compile --aot failed ({status}) — --aot requires Bun 1.5+, currently available via bun upgrade --canary"
        ));
    }
    file_ref(output, &dest)
}

fn prune_aot_embedded_server_artifacts(
    output: &Path,
    views: &mut [BuiltView],
) -> Result<(), String> {
    for view in views.iter_mut() {
        if let Some(ref mut server) = view.server {
            server.imports.clear();
        }
    }
    let ssr_dir = output.join("ssr");
    if ssr_dir.exists() {
        fs::remove_dir_all(&ssr_dir).map_err(|e| format!("bifrost: remove ssr dir: {e}"))?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViteManifestEntry {
    file: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    is_entry: bool,
    #[serde(default)]
    imports: Vec<String>,
    #[serde(default)]
    dynamic_imports: Vec<String>,
    #[serde(default)]
    css: Vec<String>,
}

type ViteManifest = HashMap<String, ViteManifestEntry>;

fn collect_external_dev_views(
    output: &Path,
    plans: &[ViewPlan],
    default_fw: Framework,
) -> Result<(Vec<BuiltView>, Vec<FileRef>), String> {
    let mut views = Vec::with_capacity(plans.len());
    let mut files = Vec::with_capacity(plans.len());
    for plan in plans {
        if plan.mode != "mount" || plan.server_file.is_some() {
            return Err("bifrost: external Vite development requires mount views".to_string());
        }
        let r = file_ref(output, &plan.client_file)?;
        let view_fw = if plan.framework != default_fw {
            plan.framework.name().to_string()
        } else {
            String::new()
        };
        views.push(BuiltView {
            id: plan.id.clone(),
            source: plan.source.clone(),
            mode: plan.mode.clone(),
            framework: view_fw,
            client: AssetSet {
                entry: r.clone(),
                styles: Vec::new(),
                imports: Vec::new(),
            },
            server: None,
        });
        files.push(r);
    }
    Ok((views, files))
}

fn collect_built_views(
    output: &Path,
    plans: &[ViewPlan],
    development: bool,
    default_fw: Framework,
) -> Result<(Vec<BuiltView>, Vec<FileRef>), String> {
    let client_manifest_path = output.join("dist").join("client-manifest.json");
    let client_manifest = if client_manifest_path.exists() {
        let m = read_vite_manifest(&client_manifest_path)?;
        let _ = fs::remove_file(&client_manifest_path);
        m
    } else {
        HashMap::new()
    };

    let server_manifest_path = output.join("ssr").join("server-manifest.json");
    let server_manifest = if !development && server_manifest_path.exists() {
        let m = read_vite_manifest(&server_manifest_path)?;
        fs::remove_file(&server_manifest_path)
            .map_err(|e| format!("bifrost: remove server-manifest.json: {e}"))?;
        m
    } else {
        HashMap::new()
    };

    let client_files = collect_refs(output, &output.join("dist"))?;
    let mut views = Vec::with_capacity(plans.len());
    for plan in plans {
        let (client_key, client_rec) =
            vite_entry(&client_manifest, &format!("{}-client", plan.id))?;
        let client_entry = file_ref(output, &output.join("dist").join(&client_rec.file))?;
        let (import_paths, style_paths) = vite_client_deps(&client_manifest, client_key);
        let imports = refs_for_rel_paths(output, &output.join("dist"), &import_paths)?;
        let styles = refs_for_rel_paths(output, &output.join("dist"), &style_paths)?;
        let view_fw = if plan.framework != default_fw {
            plan.framework.name().to_string()
        } else {
            String::new()
        };
        let mut view = BuiltView {
            id: plan.id.clone(),
            source: plan.source.clone(),
            mode: plan.mode.clone(),
            framework: view_fw,
            client: AssetSet {
                entry: client_entry,
                styles,
                imports,
            },
            server: None,
        };
        if !development && plan.server_file.is_some() {
            let server_name = format!("{}-server", plan.id);
            let (_, server_rec) = vite_entry(&server_manifest, &server_name)?;
            let entry = file_ref(output, &output.join("ssr").join(&server_rec.file))?;
            let server_paths = vite_server_deps(&server_manifest, &server_name);
            let server_imports = refs_for_rel_paths(output, &output.join("ssr"), &server_paths)?;
            view.server = Some(ServerAssets {
                entry,
                imports: server_imports,
            });
        }
        views.push(view);
    }
    Ok((views, client_files))
}

fn read_vite_manifest(path: &Path) -> Result<ViteManifest, String> {
    let data = fs::read(path).map_err(|e| format!("bifrost: read Vite manifest: {e}"))?;
    serde_json::from_slice(&data).map_err(|e| format!("bifrost: decode Vite manifest: {e}"))
}

fn vite_entry<'a>(
    manifest: &'a ViteManifest,
    name: &str,
) -> Result<(&'a str, &'a ViteManifestEntry), String> {
    for (k, v) in manifest {
        if v.is_entry && v.name == name {
            return Ok((k.as_str(), v));
        }
    }
    Err(format!("bifrost: Vite manifest has no entry {name:?}"))
}

fn vite_client_deps(manifest: &ViteManifest, entry_key: &str) -> (Vec<String>, Vec<String>) {
    let mut seen_modules = HashSet::new();
    let mut seen_imports = HashSet::new();
    let mut seen_styles = HashSet::new();
    let mut imports = Vec::new();
    let mut styles = Vec::new();

    fn walk(
        key: &str,
        manifest: &ViteManifest,
        seen_modules: &mut HashSet<String>,
        seen_imports: &mut HashSet<String>,
        seen_styles: &mut HashSet<String>,
        imports: &mut Vec<String>,
        styles: &mut Vec<String>,
    ) {
        if !seen_modules.insert(key.to_string()) {
            return;
        }
        let Some(entry) = manifest.get(key) else {
            return;
        };
        for css in &entry.css {
            if seen_styles.insert(css.clone()) {
                styles.push(css.clone());
            }
        }
        for imp in &entry.imports {
            if let Some(rec) = manifest.get(imp)
                && seen_imports.insert(rec.file.clone())
            {
                imports.push(rec.file.clone());
            }
            walk(
                imp,
                manifest,
                seen_modules,
                seen_imports,
                seen_styles,
                imports,
                styles,
            );
        }
    }
    walk(
        entry_key,
        manifest,
        &mut seen_modules,
        &mut seen_imports,
        &mut seen_styles,
        &mut imports,
        &mut styles,
    );
    (imports, styles)
}

fn vite_server_deps(manifest: &ViteManifest, entry_name: &str) -> Vec<String> {
    let Ok((entry_key, _)) = vite_entry(manifest, entry_name) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut files = BTreeSet::new();
    fn walk(
        key: &str,
        manifest: &ViteManifest,
        seen: &mut HashSet<String>,
        files: &mut BTreeSet<String>,
    ) {
        if !seen.insert(key.to_string()) {
            return;
        }
        let Some(entry) = manifest.get(key) else {
            return;
        };
        for imp in entry.imports.iter().chain(entry.dynamic_imports.iter()) {
            if let Some(rec) = manifest.get(imp) {
                files.insert(rec.file.clone());
            }
            walk(imp, manifest, seen, files);
        }
    }
    walk(entry_key, manifest, &mut seen, &mut files);
    files.into_iter().collect()
}

fn refs_for_rel_paths(root: &Path, dir: &Path, paths: &[String]) -> Result<Vec<FileRef>, String> {
    let mut refs = Vec::with_capacity(paths.len());
    for rel in paths {
        refs.push(file_ref(root, &dir.join(rel))?);
    }
    Ok(refs)
}

fn collect_refs(root: &Path, dir: &Path) -> Result<Vec<FileRef>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut refs = Vec::new();
    fn walk(root: &Path, dir: &Path, refs: &mut Vec<FileRef>) -> Result<(), String> {
        let entries = fs::read_dir(dir).map_err(|e| format!("bifrost: read dir: {e}"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("bifrost: read dir: {e}"))?;
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, refs)?;
            } else {
                refs.push(file_ref(root, &path)?);
            }
        }
        Ok(())
    }
    walk(root, dir, &mut refs)?;
    refs.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(refs)
}

#[allow(clippy::too_many_arguments)]
async fn build_routes(
    output: &Path,
    spec: &protocol::Spec,
    generated: &[GeneratedPage],
    route_views: &HashMap<String, String>,
    views: &[BuiltView],
    needs_render: bool,
    development: bool,
    static_workers: usize,
    limits: RuntimeLimits,
    fw: Framework,
    asset_base: &str,
) -> Result<Vec<BuiltRoute>, String> {
    let mut pages_by_pattern: HashMap<&str, Vec<&GeneratedPage>> = HashMap::new();
    for page in generated {
        pages_by_pattern
            .entry(page.pattern.as_str())
            .or_default()
            .push(page);
    }
    let view_map: HashMap<&str, &BuiltView> = views.iter().map(|v| (v.id.as_str(), v)).collect();

    let renderer: Option<Arc<BunIpcRenderer>> = if needs_render {
        let runtime_script = output.join("entries").join("runtime.ts");
        fs::write(&runtime_script, RUNTIME_SOURCE)
            .map_err(|e| format!("bifrost: write runtime.ts: {e}"))?;
        if which("bun").is_none() {
            return Err("bifrost: bun is required to prerender static routes".to_string());
        }
        let r = BunIpcRenderer::start("bun", &runtime_script, output, static_workers.min(4), 64)
            .await
            .map_err(|e| format!("bifrost: start static prerenderer: {e}"))?;
        Some(Arc::new(r))
    } else {
        None
    };

    let mut routes = Vec::with_capacity(spec.routes.len());
    for route in &spec.routes {
        let view_id = route_views.get(&route.pattern).cloned().unwrap_or_default();
        let mut built = BuiltRoute {
            pattern: route.pattern.clone(),
            kind: route.kind.clone(),
            view_id: view_id.clone(),
            documents: Vec::new(),
        };
        if route.kind == "static" {
            let built_view = view_map
                .get(view_id.as_str())
                .ok_or_else(|| format!("bifrost: missing view {view_id:?}"))?;
            let view_fw = if built_view.framework.is_empty() {
                fw
            } else {
                Framework::for_name(&built_view.framework)?
            };
            let pages = pages_by_pattern
                .get(route.pattern.as_str())
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            built.documents = if development {
                write_dev_static_documents(output, built_view, pages, view_fw)?
            } else {
                let r = renderer
                    .as_ref()
                    .ok_or_else(|| "bifrost: static renderer not initialized".to_string())?;
                render_static_pages(
                    Arc::clone(r),
                    output,
                    built_view,
                    pages,
                    static_workers,
                    limits,
                    view_fw,
                    asset_base,
                )
                .await?
            };
        }
        routes.push(built);
    }
    Ok(routes)
}

fn write_dev_static_documents(
    output: &Path,
    built_view: &BuiltView,
    pages: &[&GeneratedPage],
    fw: Framework,
) -> Result<Vec<Document>, String> {
    let shell =
        Shell::new_for_framework(&built_view.client, "", fw.name()).map_err(|e| e.to_string())?;
    let mut docs = Vec::with_capacity(pages.len());
    for page in pages {
        let safe_props = escape_script_json(page.props.get().as_bytes());
        let html = shell.render_buffered(&[], &[], &safe_props, &page.document);
        let file_path = output
            .join("pages")
            .join(format!("{}.html", digest_str(&page.path)));
        fs::write(&file_path, &html)
            .map_err(|e| format!("bifrost: write {}: {e}", file_path.display()))?;
        let r = file_ref(output, &file_path)?;
        docs.push(Document {
            path: page.path.clone(),
            file: r,
            props: Some(page.props.clone()),
            document: page.document.clone(),
        });
    }
    Ok(docs)
}

#[allow(clippy::too_many_arguments)]
async fn render_static_pages(
    renderer: Arc<BunIpcRenderer>,
    output: &Path,
    built_view: &BuiltView,
    pages: &[&GeneratedPage],
    workers: usize,
    limits: RuntimeLimits,
    fw: Framework,
    asset_base: &str,
) -> Result<Vec<Document>, String> {
    if pages.is_empty() {
        return Ok(Vec::new());
    }
    let server = built_view.server.as_ref().ok_or_else(|| {
        format!(
            "bifrost: static view {:?} missing server entry",
            built_view.id
        )
    })?;
    let entry_path = output
        .join(&server.entry.path)
        .to_string_lossy()
        .into_owned();
    let shell = Arc::new(
        Shell::new_for_framework(&built_view.client, asset_base, fw.name())
            .map_err(|e| e.to_string())?,
    );
    let sem = Arc::new(tokio::sync::Semaphore::new(workers.min(pages.len()).max(1)));
    let mut handles = Vec::with_capacity(pages.len());

    for (index, &page) in pages.iter().enumerate() {
        let renderer = Arc::clone(&renderer);
        let shell = Arc::clone(&shell);
        let sem = Arc::clone(&sem);
        let entry = entry_path.clone();
        let output_dir = output.to_path_buf();
        let page = page.clone();

        handles.push(tokio::spawn(async move {
            let _permit = sem
                .acquire()
                .await
                .map_err(|_| "bifrost: static worker semaphore closed".to_string())?;
            let rendered = renderer
                .render(RenderRequest {
                    entry: &entry,
                    props_json: page.props.get().as_bytes(),
                    head_only: false,
                })
                .await
                .map_err(|e| format!("bifrost: prerender {:?}: {e}", page.path))?;
            let (head, body) = match rendered {
                RenderOutput::Buffered { head, body } => (head.to_vec(), body.to_vec()),
                RenderOutput::Stream { head, mut body } => {
                    let mut buf = Vec::new();
                    while let Some(chunk) = body.recv().await {
                        let chunk = chunk
                            .map_err(|e| format!("bifrost: prerender {:?}: {e}", page.path))?;
                        if chunk.len() > limits.max_frame_bytes {
                            return Err(format!(
                                "bifrost: prerender {:?}: body frame exceeds {} bytes",
                                page.path, limits.max_frame_bytes
                            ));
                        }
                        buf.extend_from_slice(&chunk);
                    }
                    (head.to_vec(), buf)
                }
            };
            if head.len() > limits.max_head_bytes {
                return Err(format!(
                    "bifrost: prerender {:?}: head exceeds {} bytes",
                    page.path, limits.max_head_bytes
                ));
            }
            let safe_props = escape_script_json(page.props.get().as_bytes());
            let html = shell.render_buffered(&head, &body, &safe_props, &page.document);
            let file_path = output_dir
                .join("pages")
                .join(format!("{}.html", digest_str(&page.path)));
            fs::write(&file_path, &html)
                .map_err(|e| format!("bifrost: write {}: {e}", file_path.display()))?;
            let r = file_ref(&output_dir, &file_path)?;
            Ok::<(usize, Document), String>((
                index,
                Document {
                    path: page.path,
                    file: r,
                    props: Some(page.props),
                    document: page.document,
                },
            ))
        }));
    }

    let mut ordered: Vec<Option<Document>> = vec![None; pages.len()];
    for handle in handles {
        let (index, doc) = handle
            .await
            .map_err(|e| format!("bifrost: static render task panicked: {e}"))??;
        ordered[index] = Some(doc);
    }
    Ok(ordered.into_iter().flatten().collect())
}

fn prune_build_only_server_artifacts(
    output: &Path,
    routes: &[BuiltRoute],
    views: &mut [BuiltView],
) -> Result<(), String> {
    let needed: HashSet<&str> = routes
        .iter()
        .filter(|r| r.kind == "server")
        .map(|r| r.view_id.as_str())
        .collect();
    let mut kept_files: HashSet<String> = HashSet::new();
    for view in views.iter_mut() {
        let Some(ref server) = view.server else {
            continue;
        };
        if !needed.contains(view.id.as_str()) {
            view.server = None;
            continue;
        }
        kept_files.insert(server.entry.path.clone());
        for imp in &server.imports {
            kept_files.insert(imp.path.clone());
        }
    }
    let ssr_dir = output.join("ssr");
    if needed.is_empty() {
        if ssr_dir.exists() {
            fs::remove_dir_all(&ssr_dir).map_err(|e| format!("bifrost: remove ssr dir: {e}"))?;
        }
        return Ok(());
    }
    if !ssr_dir.exists() {
        return Ok(());
    }
    fn walk(output: &Path, dir: &Path, kept: &HashSet<String>) -> Result<(), String> {
        let entries = fs::read_dir(dir).map_err(|e| format!("bifrost: read ssr dir: {e}"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("bifrost: read ssr dir: {e}"))?;
            let path = entry.path();
            if path.is_dir() {
                walk(output, &path, kept)?;
            } else {
                let rel = path_to_slash(path.strip_prefix(output).unwrap_or(&path));
                if !kept.contains(&rel) {
                    fs::remove_file(&path)
                        .map_err(|e| format!("bifrost: remove {}: {e}", path.display()))?;
                }
            }
        }
        Ok(())
    }
    walk(output, &ssr_dir, &kept_files)
}

#[derive(Serialize)]
struct CompressRequest {
    dir: String,
    paths: Vec<String>,
}

fn compress_artifacts(
    output: &Path,
    refs: &[FileRef],
    prune_raw_when_gzipped: bool,
) -> Result<Vec<EncodedFile>, String> {
    const MIN_COMPRESS_BYTES: i64 = 512;
    let mut paths_set = BTreeSet::new();
    let mut raw_sizes: HashMap<String, i64> = HashMap::new();
    for r in refs {
        if r.size < MIN_COMPRESS_BYTES {
            continue;
        }
        let ext = Path::new(&r.path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        if matches!(
            ext,
            "css" | "html" | "js" | "json" | "mjs" | "svg" | "txt" | "xml"
        ) {
            paths_set.insert(r.path.clone());
            raw_sizes.insert(r.path.clone(), r.size);
        }
    }
    if paths_set.is_empty() {
        return Ok(Vec::new());
    }
    let paths: Vec<String> = paths_set.into_iter().collect();
    let req_bytes = serde_json::to_vec(&CompressRequest {
        dir: output.to_string_lossy().into_owned(),
        paths: paths.clone(),
    })
    .map_err(|e| format!("bifrost: encode compress request: {e}"))?;

    let script = output.join("entries").join("compress.ts");
    fs::write(&script, COMPRESS_SOURCE).map_err(|e| format!("bifrost: write compress.ts: {e}"))?;

    let mut child = Command::new("bun")
        .arg("run")
        .arg(&script)
        .current_dir(output)
        .env("BIFROST", "1")
        .env("BIFROST_BUILD", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("bifrost: start bun compress: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&req_bytes)
            .map_err(|e| format!("bifrost: write compress stdin: {e}"))?;
    }
    let status = child
        .wait()
        .map_err(|e| format!("bifrost: wait bun compress: {e}"))?;
    if !status.success() {
        return Err(format!("bifrost: compress artifacts failed ({status})"));
    }

    let mut encoded = Vec::with_capacity(paths.len() * 2);
    for candidate in &paths {
        let orig_size = raw_sizes.get(candidate).copied().unwrap_or(0);
        let mut kept_gzip = false;
        for (enc_name, suffix) in [("br", ".br"), ("gzip", ".gz")] {
            let file_path = output.join(format!("{candidate}{suffix}"));
            let r = file_ref(output, &file_path)
                .map_err(|e| format!("bifrost: compress {candidate:?}: {e}"))?;
            if r.size < orig_size {
                if enc_name == "gzip" {
                    kept_gzip = true;
                }
                encoded.push(EncodedFile {
                    path: candidate.clone(),
                    encoding: enc_name.to_string(),
                    file: r,
                });
            } else {
                let _ = fs::remove_file(&file_path);
            }
        }
        // In single-binary embed mode, drop the redundant uncompressed copy when
        // gzip exists; the runtime transparently gunzips on demand for identity-only clients.
        if prune_raw_when_gzipped && kept_gzip {
            let _ = fs::remove_file(output.join(candidate));
        }
    }
    Ok(encoded)
}

fn copy_public(source_root: &Path, output: &Path) -> Result<Vec<PublicAsset>, String> {
    let root = source_root.join("public");
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut assets = Vec::new();
    fn walk(
        root: &Path,
        dir: &Path,
        output: &Path,
        assets: &mut Vec<PublicAsset>,
    ) -> Result<(), String> {
        let entries = fs::read_dir(dir).map_err(|e| format!("bifrost: read public dir: {e}"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("bifrost: read public dir: {e}"))?;
            let path = entry.path();
            let ft = entry
                .file_type()
                .map_err(|e| format!("bifrost: stat public entry: {e}"))?;
            if ft.is_symlink() {
                return Err(format!(
                    "bifrost: public symlink {:?} is not allowed",
                    path.display()
                ));
            }
            if ft.is_dir() {
                walk(root, &path, output, assets)?;
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let dest = output.join("public").join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("bifrost: create public subdir: {e}"))?;
            }
            fs::copy(&path, &dest)
                .map_err(|e| format!("bifrost: copy public {}: {e}", path.display()))?;
            let public_url = format!("/{}", path_to_slash(rel));
            if public_url
                .chars()
                .any(|c| matches!(c, ' ' | '?' | '#' | '%' | '{' | '}'))
            {
                return Err(format!(
                    "bifrost: public file {:?} requires URL escaping; rename it",
                    rel.display()
                ));
            }
            let r = file_ref(output, &dest)?;
            assets.push(PublicAsset {
                url: public_url,
                file: r,
            });
        }
        Ok(())
    }
    walk(&root, &root, output, &mut assets)?;
    assets.sort_by(|a, b| a.url.cmp(&b.url));
    Ok(assets)
}

fn validate_public_ownership(spec: &protocol::Spec, assets: &[PublicAsset]) -> Result<(), String> {
    for asset in assets {
        for route in &spec.routes {
            if route.pattern.contains("{path...}") {
                continue;
            }
            if route_matches_static_url(&route.pattern, &asset.url) {
                return Err(format!(
                    "bifrost: public URL {:?} conflicts with page pattern {:?}",
                    asset.url, route.pattern
                ));
            }
        }
    }
    Ok(())
}

fn route_matches_static_url(pattern: &str, url: &str) -> bool {
    if pattern == "/{$}" {
        return url == "/";
    }
    let clean = pattern.trim_end_matches("/{$}");
    let pat_segs: Vec<&str> = clean.trim_start_matches('/').split('/').collect();
    let url_segs: Vec<&str> = url.trim_start_matches('/').split('/').collect();
    for (i, &p) in pat_segs.iter().enumerate() {
        if p.starts_with('{') && p.ends_with("...}") {
            return true;
        }
        let Some(&u) = url_segs.get(i) else {
            return false;
        };
        if p.starts_with('{') && p.ends_with('}') {
            continue;
        }
        if p != u {
            return false;
        }
    }
    pat_segs.len() == url_segs.len()
}

pub fn export_static(build_dir: &Path, export_dir: &Path) -> Result<(), String> {
    let manifest_bytes = fs::read(build_dir.join("manifest.json"))
        .map_err(|e| format!("bifrost: read manifest for export: {e}"))?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("bifrost: decode manifest for export: {e}"))?;
    for route in &manifest.routes {
        if route.kind == "server" {
            return Err(format!(
                "bifrost: --export requires Static or Client routes; route {:?} is server",
                route.pattern
            ));
        }
    }
    let fw = Framework::for_name(&manifest.toolchain.view)?;
    let views: HashMap<&str, &BuiltView> =
        manifest.views.iter().map(|v| (v.id.as_str(), v)).collect();

    let abs_export = if export_dir.is_absolute() {
        export_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("bifrost: cwd: {e}"))?
            .join(export_dir)
    };
    let parent = abs_export
        .parent()
        .ok_or_else(|| "bifrost: invalid export directory".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("bifrost: create export parent: {e}"))?;
    let staging = make_temp_dir(parent, ".bifrost-export-")?;
    let res = (|| -> Result<(), String> {
        for file in &manifest.client_files {
            let src = build_dir.join(&file.path);
            let dst = staging.join("_bifrost").join(&file.path);
            if let Some(p) = dst.parent() {
                fs::create_dir_all(p).map_err(|e| format!("bifrost: mkdir: {e}"))?;
            }
            fs::copy(&src, &dst).map_err(|e| format!("bifrost: copy {}: {e}", src.display()))?;
        }
        for asset in &manifest.public {
            let rel = asset.url.trim_start_matches('/');
            if rel.is_empty() {
                continue;
            }
            let src = build_dir.join(&asset.file.path);
            let dst = staging.join(rel);
            if let Some(p) = dst.parent() {
                fs::create_dir_all(p).map_err(|e| format!("bifrost: mkdir: {e}"))?;
            }
            fs::copy(&src, &dst).map_err(|e| format!("bifrost: copy {}: {e}", src.display()))?;
        }
        for route in &manifest.routes {
            match route.kind.as_str() {
                "static" => {
                    for doc in &route.documents {
                        let src = build_dir.join(&doc.file.path);
                        let dst = staging.join(export_html_path(&doc.path));
                        if let Some(p) = dst.parent() {
                            fs::create_dir_all(p).map_err(|e| format!("bifrost: mkdir: {e}"))?;
                        }
                        fs::copy(&src, &dst)
                            .map_err(|e| format!("bifrost: copy {}: {e}", src.display()))?;
                    }
                }
                "client" => {
                    let v = views.get(route.view_id.as_str()).ok_or_else(|| {
                        format!(
                            "bifrost: export route {:?} references missing view {:?}",
                            route.pattern, route.view_id
                        )
                    })?;
                    let view_fw = if v.framework.is_empty() {
                        fw
                    } else {
                        Framework::for_name(&v.framework)?
                    };
                    let shell =
                        Shell::new_for_framework(&v.client, &manifest.asset_base, view_fw.name())
                            .map_err(|e| e.to_string())?;
                    let doc = shell.client_document();
                    let client_path = if route.pattern == "/{$}" {
                        "/"
                    } else {
                        route.pattern.trim_end_matches("/{$}")
                    };
                    let dst = staging.join(export_html_path(client_path));
                    if let Some(p) = dst.parent() {
                        fs::create_dir_all(p).map_err(|e| format!("bifrost: mkdir: {e}"))?;
                    }
                    fs::write(&dst, &doc)
                        .map_err(|e| format!("bifrost: write {}: {e}", dst.display()))?;
                }
                _ => {}
            }
        }
        let headers = "/_bifrost/dist/*\n  Cache-Control: public, max-age=31536000, immutable\n";
        fs::write(staging.join("_headers"), headers)
            .map_err(|e| format!("bifrost: write _headers: {e}"))?;
        atomic_replace_dir(&staging, &abs_export)
    })();
    if res.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    res
}

fn export_html_path(url_path: &str) -> String {
    let trimmed = url_path.trim_matches('/');
    if trimmed.is_empty() {
        "index.html".to_string()
    } else if trimmed.ends_with(".html") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/index.html")
    }
}

fn atomic_replace_dir(staging: &Path, target: &Path) -> Result<(), String> {
    let mut backup = target.as_os_str().to_os_string();
    backup.push(".old");
    let backup = PathBuf::from(backup);
    let _ = fs::remove_dir_all(&backup);
    if target.exists() {
        fs::rename(target, &backup)
            .map_err(|e| format!("bifrost: backup {}: {e}", target.display()))?;
    }
    if let Err(e) = fs::rename(staging, target) {
        let _ = fs::rename(&backup, target);
        return Err(format!("bifrost: swap {}: {e}", target.display()));
    }
    let _ = fs::remove_dir_all(&backup);
    Ok(())
}

fn make_temp_dir(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for attempt in 0..100u32 {
        let dir = parent.join(format!("{prefix}{pid}-{nanos}-{attempt}"));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("bifrost: create temp dir: {e}")),
        }
    }
    Err("bifrost: failed to allocate temp build directory".to_string())
}

pub fn file_ref(root: &Path, file_path: &Path) -> Result<FileRef, String> {
    let data =
        fs::read(file_path).map_err(|e| format!("bifrost: read {}: {e}", file_path.display()))?;
    let rel = file_path
        .strip_prefix(root)
        .map_err(|e| format!("bifrost: rel path: {e}"))?;
    Ok(FileRef {
        path: path_to_slash(rel),
        hash: digest_bytes(&data),
        size: data.len() as i64,
    })
}

fn file_refs_match(root: &Path, refs: &[FileRef]) -> bool {
    refs.iter()
        .all(|expected| file_ref(root, &root.join(&expected.path)).ok().as_ref() == Some(expected))
}

pub fn digest_str(value: &str) -> String {
    digest_bytes(value.as_bytes())
}

pub fn digest_bytes(value: &[u8]) -> String {
    hex::encode(Sha256::digest(value))
}

fn command_output(dir: &Path, name: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(name)
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("bifrost: run {name}: {e}"))?;
    if !output.status.success() {
        return Err(format!("bifrost: {name} exited with {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn supported_vite_version(version: &str) -> bool {
    let trimmed = version
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_digit());
    trimmed
        .split('.')
        .next()
        .and_then(|m| m.parse::<u32>().ok())
        == Some(8)
}

fn supported_bun_version(version: &str) -> bool {
    let mut parts = version.trim().split('.');
    let major = parts.next().and_then(|p| p.parse::<u32>().ok());
    let minor = parts.next().and_then(|p| p.parse::<u32>().ok());
    matches!((major, minor), (Some(1), Some(m)) if m >= 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_aot_runtime_source_replaces_dynamic_imports() {
        let entries = vec![
            "ssr/aaa-server-111.js".to_string(),
            "ssr/bbb-server-222.js".to_string(),
        ];
        let src = generate_aot_runtime_source(RUNTIME_SOURCE, &entries)
            .expect("AOT runtime generation should succeed");
        assert!(src.contains("import * as m_0 from \"../ssr/aaa-server-111.js\";"));
        assert!(src.contains("import * as m_1 from \"../ssr/bbb-server-222.js\";"));
        assert!(src.contains("[\"ssr/aaa-server-111.js\", m_0]"));
        assert!(src.contains("[\"aaa-server-111.js\", m_0]"));
        assert!(src.contains("staticModules.get(key) ?? staticModules.get(base)"));
        assert!(!src.contains("node:url"));
        assert!(!src.contains("node:path"));
        assert!(!src.contains("await import("));
        assert!(generate_aot_runtime_source("console.log('drifted')", &[]).is_err());
    }

    #[test]
    fn prune_aot_embedded_server_artifacts_removes_ssr_dir() {
        let tmp = std::env::temp_dir().join(format!("bifrost-aot-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("ssr")).unwrap();
        fs::write(tmp.join("ssr/view-server.js"), "export function render() {}").unwrap();

        let mut views = vec![BuiltView {
            id: "abc".into(),
            source: "app/page.svelte".into(),
            mode: "hydrate".into(),
            framework: String::new(),
            client: AssetSet {
                entry: FileRef {
                    path: "dist/view.js".into(),
                    hash: "00".into(),
                    size: 0,
                },
                styles: vec![],
                imports: vec![],
            },
            server: Some(ServerAssets {
                entry: FileRef {
                    path: "ssr/view-server.js".into(),
                    hash: "00".into(),
                    size: 27,
                },
                imports: vec![FileRef {
                    path: "ssr/chunks/a.js".into(),
                    hash: "11".into(),
                    size: 10,
                }],
            }),
        }];

        prune_aot_embedded_server_artifacts(&tmp, &mut views).unwrap();
        assert!(!tmp.join("ssr").exists());
        assert_eq!(
            views[0].server.as_ref().unwrap().entry.path,
            "ssr/view-server.js"
        );
        assert!(views[0].server.as_ref().unwrap().imports.is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }
}
