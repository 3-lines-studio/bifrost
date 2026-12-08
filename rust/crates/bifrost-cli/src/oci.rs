use crate::cargo::host_arch;
use crate::navigation::path_to_slash;
use base64::Engine;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_BUN_BASE_IMAGE: &str = "oven/bun:1-slim";
const OCI_MANIFEST_MEDIA: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_INDEX_MEDIA: &str = "application/vnd.oci.image.index.v1+json";
const OCI_CONFIG_MEDIA: &str = "application/vnd.oci.image.config.v1+json";
const OCI_LAYER_GZIP_MEDIA: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const DOCKER_MANIFEST_MEDIA: &str = "application/vnd.docker.distribution.manifest.v2+json";
const DOCKER_LIST_MEDIA: &str = "application/vnd.docker.distribution.manifest.list.v2+json";

#[derive(Debug, Clone)]
pub struct OciCopy {
    pub src: String,
    pub dst: String,
}

pub fn parse_oci_copy(spec: &str) -> Result<OciCopy, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("bifrost: --oci-copy value must not be empty".to_string());
    }
    let (src, dst, has_dst) = match trimmed.split_once(':') {
        Some((s, d)) => (s.trim(), d.trim(), true),
        None => (trimmed, "", false),
    };
    if src.is_empty() {
        return Err(format!(
            "bifrost: invalid --oci-copy {trimmed:?}: missing source path"
        ));
    }
    if has_dst && dst.is_empty() {
        return Err(format!(
            "bifrost: invalid --oci-copy {trimmed:?}: empty destination path"
        ));
    }
    Ok(OciCopy {
        src: src.to_string(),
        dst: dst.to_string(),
    })
}

pub struct OciOptions {
    pub output_path: PathBuf,
    pub binary_path: PathBuf,
    pub work_dir: PathBuf,
    pub image_ref: String,
    pub target_os: String,
    pub target_arch: String,
    pub base_image: String,
    pub needs_bun: bool,
    pub copy: Vec<OciCopy>,
    pub env: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OciDescriptor {
    media_type: String,
    digest: String,
    size: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    annotations: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    platform: Option<OciPlatform>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OciPlatform {
    architecture: String,
    os: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OciIndex {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    media_type: String,
    manifests: Vec<OciDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OciManifest {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    media_type: String,
    config: OciDescriptor,
    layers: Vec<OciDescriptor>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OciImageConfig {
    #[serde(default)]
    architecture: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    config: OciRuntimeCfg,
    #[serde(default)]
    rootfs: OciRootFs,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history: Vec<OciHistoryRow>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OciRuntimeCfg {
    #[serde(default, rename = "Env", skip_serializing_if = "Vec::is_empty")]
    env: Vec<String>,
    #[serde(default, rename = "Entrypoint", skip_serializing_if = "Vec::is_empty")]
    entrypoint: Vec<String>,
    #[serde(default, rename = "Cmd", skip_serializing_if = "Option::is_none")]
    cmd: Option<Vec<String>>,
    #[serde(
        default,
        rename = "WorkingDir",
        skip_serializing_if = "String::is_empty"
    )]
    working_dir: String,
    #[serde(
        default,
        rename = "ExposedPorts",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    exposed_ports: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OciRootFs {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    diff_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OciHistoryRow {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    created: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    created_by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    comment: String,
    #[serde(default, skip_serializing_if = "is_false")]
    empty_layer: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

struct OciLayerBlob {
    digest: String,
    media_type: String,
    data: Vec<u8>,
}

pub fn build_oci(opts: OciOptions) -> Result<(), String> {
    if opts.output_path.as_os_str().is_empty() {
        return Err("bifrost: OCI output path is required".to_string());
    }
    if opts.binary_path.as_os_str().is_empty() {
        return Err("bifrost: OCI binary path is required".to_string());
    }
    let target_os = if opts.target_os.is_empty() {
        "linux".to_string()
    } else {
        opts.target_os.clone()
    };
    if target_os != "linux" {
        return Err(format!(
            "bifrost: --oci requires a Linux target (got {target_os}; pass --target linux/amd64 or --target linux/arm64)"
        ));
    }
    let target_arch = if opts.target_arch.is_empty() {
        host_arch().to_string()
    } else {
        opts.target_arch.clone()
    };
    if target_arch != "amd64" && target_arch != "arm64" {
        return Err(format!(
            "bifrost: unsupported OCI architecture {target_arch:?} (supported: amd64, arm64)"
        ));
    }
    let image_ref = if opts.image_ref.is_empty() {
        "bifrost-app:latest".to_string()
    } else {
        opts.image_ref.clone()
    };

    let binary_data = fs::read(&opts.binary_path)
        .map_err(|e| format!("bifrost: read binary for OCI image: {e}"))?;

    let mut base_image = opts.base_image.trim().to_string();
    if base_image.is_empty() && opts.needs_bun {
        base_image = DEFAULT_BUN_BASE_IMAGE.to_string();
    }

    let mut base_layers = Vec::new();
    let mut img_cfg = OciImageConfig {
        architecture: target_arch.clone(),
        os: target_os.clone(),
        rootfs: OciRootFs {
            kind: "layers".to_string(),
            diff_ids: Vec::new(),
        },
        ..Default::default()
    };

    if !base_image.is_empty() && base_image != "scratch" {
        let (pulled_cfg, pulled_layers) = pull_base_image(&base_image, &target_os, &target_arch)
            .map_err(|e| format!("bifrost: pull OCI base image {base_image:?}: {e}"))?;
        img_cfg = pulled_cfg;
        base_layers = pulled_layers;
    }

    for entry in &opts.env {
        let Some((k, _)) = entry.split_once('=') else {
            return Err(format!(
                "bifrost: invalid OCI env {entry:?} (expected KEY=VALUE)"
            ));
        };
        if k.trim().is_empty() {
            return Err(format!(
                "bifrost: invalid OCI env {entry:?} (expected KEY=VALUE)"
            ));
        }
    }

    let (app_layer_data, diff_id) = build_app_layer(&binary_data, &opts.work_dir, &opts.copy)
        .map_err(|e| format!("bifrost: build OCI app layer: {e}"))?;
    let app_layer_digest = sha256_digest(&app_layer_data);

    img_cfg.architecture = target_arch.clone();
    img_cfg.os = target_os.clone();
    img_cfg.config.entrypoint = vec!["/app/app".to_string()];
    img_cfg.config.cmd = None;
    img_cfg.config.working_dir = "/app".to_string();
    img_cfg
        .config
        .exposed_ports
        .insert("8080/tcp".to_string(), serde_json::json!({}));
    img_cfg.config.env = with_env(
        &img_cfg.config.env,
        &["BIFROST_ADDR=0.0.0.0:8080", "XDG_CACHE_HOME=/tmp"],
    );
    if !opts.env.is_empty() {
        let refs: Vec<&str> = opts.env.iter().map(|s| s.as_str()).collect();
        img_cfg.config.env = with_env(&img_cfg.config.env, &refs);
        for entry in &opts.env {
            if let Some((k, v)) = entry.split_once('=')
                && k == "PORT"
                && let Ok(p) = v.trim().parse::<u16>()
                && p > 0
            {
                img_cfg
                    .config
                    .exposed_ports
                    .insert(format!("{p}/tcp"), serde_json::json!({}));
            }
        }
    }
    img_cfg.rootfs.kind = "layers".to_string();
    img_cfg.rootfs.diff_ids.push(diff_id);
    img_cfg.history.push(OciHistoryRow {
        created_by: "bifrost build --oci".to_string(),
        ..Default::default()
    });

    let config_bytes =
        serde_json::to_vec(&img_cfg).map_err(|e| format!("bifrost: encode OCI config: {e}"))?;
    let config_digest = sha256_digest(&config_bytes);

    let mut all_layers = base_layers;
    all_layers.push(OciLayerBlob {
        digest: app_layer_digest,
        media_type: OCI_LAYER_GZIP_MEDIA.to_string(),
        data: app_layer_data,
    });

    let mut layer_descriptors = Vec::with_capacity(all_layers.len());
    let mut docker_layer_paths = Vec::with_capacity(all_layers.len());
    for layer in &all_layers {
        let mt = if layer.media_type.is_empty() {
            OCI_LAYER_GZIP_MEDIA.to_string()
        } else {
            layer.media_type.clone()
        };
        layer_descriptors.push(OciDescriptor {
            media_type: mt,
            digest: layer.digest.clone(),
            size: layer.data.len() as i64,
            annotations: None,
            platform: None,
        });
        docker_layer_paths.push(format!(
            "blobs/sha256/{}",
            layer.digest.trim_start_matches("sha256:")
        ));
    }

    let manifest = OciManifest {
        schema_version: 2,
        media_type: OCI_MANIFEST_MEDIA.to_string(),
        config: OciDescriptor {
            media_type: OCI_CONFIG_MEDIA.to_string(),
            digest: config_digest.clone(),
            size: config_bytes.len() as i64,
            annotations: None,
            platform: None,
        },
        layers: layer_descriptors,
    };
    let manifest_bytes =
        serde_json::to_vec(&manifest).map_err(|e| format!("bifrost: encode OCI manifest: {e}"))?;
    let manifest_digest = sha256_digest(&manifest_bytes);

    let mut annotations = BTreeMap::new();
    annotations.insert(
        "io.containerd.image.name".to_string(),
        canonical_image_name(&image_ref),
    );
    annotations.insert(
        "org.opencontainers.image.ref.name".to_string(),
        image_ref.clone(),
    );

    let index = OciIndex {
        schema_version: 2,
        media_type: OCI_INDEX_MEDIA.to_string(),
        manifests: vec![OciDescriptor {
            media_type: OCI_MANIFEST_MEDIA.to_string(),
            digest: manifest_digest.clone(),
            size: manifest_bytes.len() as i64,
            annotations: Some(annotations),
            platform: Some(OciPlatform {
                os: target_os,
                architecture: target_arch,
            }),
        }],
    };
    let index_bytes =
        serde_json::to_vec(&index).map_err(|e| format!("bifrost: encode OCI index: {e}"))?;

    let docker_manifest = serde_json::to_vec(&serde_json::json!([{
        "Config": format!("blobs/sha256/{}", config_digest.trim_start_matches("sha256:")),
        "RepoTags": [image_ref],
        "Layers": docker_layer_paths,
    }]))
    .map_err(|e| format!("bifrost: encode docker manifest: {e}"))?;

    let abs_output = if opts.output_path.is_absolute() {
        opts.output_path
    } else {
        std::env::current_dir()
            .map_err(|e| format!("bifrost: cwd: {e}"))?
            .join(opts.output_path)
    };
    let parent = abs_output
        .parent()
        .ok_or_else(|| "bifrost: invalid OCI output path".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("bifrost: mkdir: {e}"))?;

    let temp_path = parent.join(format!(".bifrost-oci-{}.tar", std::process::id()));
    let write_res = (|| -> Result<(), String> {
        let file = fs::File::create(&temp_path).map_err(|e| format!("bifrost: create tar: {e}"))?;
        let mut tw = tar::Builder::new(file);
        write_tar_blob(
            &mut tw,
            "oci-layout",
            br#"{"imageLayoutVersion":"1.0.0"}"#,
            0o644,
        )?;
        write_tar_blob(&mut tw, "index.json", &index_bytes, 0o644)?;
        write_tar_blob(&mut tw, "manifest.json", &docker_manifest, 0o644)?;
        write_tar_blob(
            &mut tw,
            &format!(
                "blobs/sha256/{}",
                manifest_digest.trim_start_matches("sha256:")
            ),
            &manifest_bytes,
            0o644,
        )?;
        write_tar_blob(
            &mut tw,
            &format!(
                "blobs/sha256/{}",
                config_digest.trim_start_matches("sha256:")
            ),
            &config_bytes,
            0o644,
        )?;
        let mut seen = HashSet::new();
        seen.insert(manifest_digest);
        seen.insert(config_digest);
        for layer in &all_layers {
            if !seen.insert(layer.digest.clone()) {
                continue;
            }
            write_tar_blob(
                &mut tw,
                &format!(
                    "blobs/sha256/{}",
                    layer.digest.trim_start_matches("sha256:")
                ),
                &layer.data,
                0o644,
            )?;
        }
        tw.finish()
            .map_err(|e| format!("bifrost: finish OCI tar: {e}"))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(e);
    }
    fs::rename(&temp_path, &abs_output).map_err(|e| format!("bifrost: rename OCI archive: {e}"))?;
    Ok(())
}

fn write_tar_blob<W: Write>(
    tw: &mut tar::Builder<W>,
    name: &str,
    data: &[u8],
    mode: u32,
) -> Result<(), String> {
    let mut header = tar::Header::new_ustar();
    header
        .set_path(name)
        .map_err(|e| format!("tar path {name}: {e}"))?;
    header.set_size(data.len() as u64);
    header.set_mode(mode);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    tw.append(&header, data)
        .map_err(|e| format!("tar append {name}: {e}"))
}

fn build_app_layer(
    binary_data: &[u8],
    work_dir: &Path,
    copies: &[OciCopy],
) -> Result<(Vec<u8>, String), String> {
    let mut raw_buf = Vec::new();
    {
        let mut tw = tar::Builder::new(&mut raw_buf);
        let mut written_dirs: HashSet<String> = HashSet::new();

        ensure_tar_dir(&mut tw, &mut written_dirs, "app", 0o755)?;
        ensure_tar_dir(&mut tw, &mut written_dirs, "tmp", 0o1777)?;
        write_tar_blob(&mut tw, "app/app", binary_data, 0o755)?;

        if !copies.is_empty() {
            let base_dir = if work_dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                work_dir
            };
            let mut entries: Vec<(String, PathBuf, u32)> = Vec::new();
            let mut seen_files: HashSet<String> = HashSet::new();
            seen_files.insert("app/app".to_string());

            for item in copies {
                let host_src = if Path::new(&item.src).is_absolute() {
                    PathBuf::from(&item.src)
                } else {
                    base_dir.join(&item.src)
                };
                let meta =
                    fs::metadata(&host_src).map_err(|e| format!("stat {}: {e}", item.src))?;
                let dst_root = resolve_container_copy_dest(&item.src, &item.dst)?;
                if !meta.is_dir() {
                    if seen_files.insert(dst_root.clone()) {
                        let mode = if meta.permissions().mode() & 0o111 != 0 {
                            0o755
                        } else {
                            0o644
                        };
                        entries.push((dst_root, host_src, mode));
                    }
                    continue;
                }
                collect_copy_dir(
                    &host_src,
                    &host_src,
                    &dst_root,
                    &mut tw,
                    &mut written_dirs,
                    &mut seen_files,
                    &mut entries,
                )?;
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (dst, src, mode) in entries {
                if let Some((parent, _)) = dst.rsplit_once('/')
                    && !parent.is_empty()
                {
                    ensure_tar_dir(&mut tw, &mut written_dirs, parent, 0o755)?;
                }
                let data = fs::read(&src).map_err(|e| format!("read {}: {e}", src.display()))?;
                write_tar_blob(&mut tw, &dst, &data, mode)?;
            }
        }
        tw.finish()
            .map_err(|e| format!("finish app layer tar: {e}"))?;
    }

    let diff_id = sha256_digest(&raw_buf);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&raw_buf)
        .map_err(|e| format!("gzip app layer: {e}"))?;
    let compressed = encoder
        .finish()
        .map_err(|e| format!("finish gzip app layer: {e}"))?;
    Ok((compressed, diff_id))
}

fn ensure_tar_dir<W: Write>(
    tw: &mut tar::Builder<W>,
    written_dirs: &mut HashSet<String>,
    dir_path: &str,
    mode: u32,
) -> Result<(), String> {
    let clean = dir_path.trim_matches('/');
    if clean.is_empty() || clean == "." {
        return Ok(());
    }
    let parts: Vec<&str> = clean.split('/').filter(|p| !p.is_empty()).collect();
    let mut cur = String::new();
    for (i, part) in parts.iter().enumerate() {
        if !cur.is_empty() {
            cur.push('/');
        }
        cur.push_str(part);
        let key = format!("{cur}/");
        if !written_dirs.insert(key.clone()) {
            continue;
        }
        let dir_mode = if i == parts.len() - 1 { mode } else { 0o755 };
        let mut header = tar::Header::new_ustar();
        header
            .set_path(&key)
            .map_err(|e| format!("tar dir path {key}: {e}"))?;
        header.set_size(0);
        header.set_mode(dir_mode);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(tar::EntryType::Directory);
        header.set_cksum();
        tw.append(&header, std::io::empty())
            .map_err(|e| format!("tar append dir {key}: {e}"))?;
    }
    Ok(())
}

fn collect_copy_dir<W: Write>(
    root: &Path,
    dir: &Path,
    dst_root: &str,
    tw: &mut tar::Builder<W>,
    written_dirs: &mut HashSet<String>,
    seen_files: &mut HashSet<String>,
    entries: &mut Vec<(String, PathBuf, u32)>,
) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| format!("walk {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("walk {}: {e}", dir.display()))?;
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let container_path = format!("{dst_root}/{}", path_to_slash(rel));
        let ft = entry
            .file_type()
            .map_err(|e| format!("stat {}: {e}", path.display()))?;
        if ft.is_dir() {
            ensure_tar_dir(tw, written_dirs, &container_path, 0o755)?;
            collect_copy_dir(root, &path, dst_root, tw, written_dirs, seen_files, entries)?;
        } else if ft.is_file() && seen_files.insert(container_path.clone()) {
            let meta = entry
                .metadata()
                .map_err(|e| format!("meta {}: {e}", path.display()))?;
            let mode = if meta.permissions().mode() & 0o111 != 0 {
                0o755
            } else {
                0o644
            };
            entries.push((container_path, path, mode));
        }
    }
    Ok(())
}

fn resolve_container_copy_dest(src: &str, dst: &str) -> Result<String, String> {
    if dst.is_empty() {
        let clean = src.replace('\\', "/");
        let clean = clean.trim_start_matches("./");
        if clean.starts_with('/')
            || clean == "."
            || clean == ".."
            || clean.starts_with("../")
            || clean.contains("/../")
        {
            return Err(format!(
                "bifrost: --oci-copy {src:?} requires an explicit container destination (src:dst)"
            ));
        }
        return Ok(format!("app/{clean}"));
    }
    if dst.contains("..") {
        return Err(format!(
            "bifrost: --oci-copy destination {dst:?} must not contain '..'"
        ));
    }
    let clean = dst.replace('\\', "/");
    let clean = clean.trim_matches('/');
    if clean.is_empty() || clean == "." {
        return Err(format!("bifrost: invalid --oci-copy destination {dst:?}"));
    }
    Ok(clean.to_string())
}

fn with_env(base: &[String], overrides: &[&str]) -> Vec<String> {
    let keys: HashSet<&str> = overrides
        .iter()
        .filter_map(|e| e.split_once('=').map(|(k, _)| k))
        .collect();
    let mut out: Vec<String> = base
        .iter()
        .filter(|e| {
            e.split_once('=')
                .map(|(k, _)| !keys.contains(k))
                .unwrap_or(true)
        })
        .cloned()
        .collect();
    for &o in overrides {
        out.push(o.to_string());
    }
    out
}

fn sha256_digest(data: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(data)))
}

fn parse_image_ref(reference: &str) -> (String, String, String) {
    let mut r = reference.trim();
    let mut tag = "latest";
    if let Some((head, digest)) = r.split_once('@') {
        r = head;
        tag = digest;
    } else if let Some(colon) = r.rfind(':')
        && !r[colon..].contains('/')
    {
        tag = &r[colon + 1..];
        r = &r[..colon];
    }
    let (mut registry, repo) = match r.split_once('/') {
        Some((first, rest))
            if first.contains('.') || first.contains(':') || first == "localhost" =>
        {
            (first.to_string(), rest.to_string())
        }
        Some(_) => ("registry-1.docker.io".to_string(), r.to_string()),
        None => ("registry-1.docker.io".to_string(), format!("library/{r}")),
    };
    if registry == "docker.io" {
        registry = "registry-1.docker.io".to_string();
    }
    (registry, repo, tag.to_string())
}

fn canonical_image_name(reference: &str) -> String {
    let (mut registry, repo, tag) = parse_image_ref(reference);
    if registry == "registry-1.docker.io" {
        registry = "docker.io".to_string();
    }
    if tag.starts_with("sha256:") {
        format!("{registry}/{repo}@{tag}")
    } else {
        format!("{registry}/{repo}:{tag}")
    }
}

fn oci_cache_root() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("bifrost").join("oci-cache");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".cache")
            .join("bifrost")
            .join("oci-cache");
    }
    std::env::temp_dir().join("bifrost-oci-cache")
}

fn pull_base_image(
    reference: &str,
    target_os: &str,
    target_arch: &str,
) -> Result<(OciImageConfig, Vec<OciLayerBlob>), String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(120))
        .build();
    let (registry, repo, tag) = parse_image_ref(reference);
    let (username, password) = resolve_registry_auth(&registry);
    let scheme = if registry.starts_with("127.0.0.1") || registry.starts_with("localhost") {
        "http"
    } else {
        "https"
    };
    let base_url = format!("{scheme}://{registry}/v2/{repo}");

    let mut token = String::new();
    let mut use_basic = false;

    let mut do_get = |url: &str, accept: &str| -> Result<Vec<u8>, String> {
        let send = |tok: &str, basic: bool| -> Result<ureq::Response, Box<ureq::Error>> {
            let mut req = agent.get(url);
            if !accept.is_empty() {
                req = req.set("Accept", accept);
            }
            if !tok.is_empty() {
                req = req.set("Authorization", &format!("Bearer {tok}"));
            } else if basic && (!username.is_empty() || !password.is_empty()) {
                let encoded = base64::engine::general_purpose::STANDARD
                    .encode(format!("{username}:{password}"));
                req = req.set("Authorization", &format!("Basic {encoded}"));
            }
            req.call().map_err(Box::new)
        };

        let resp = match send(&token, use_basic) {
            Ok(r) => r,
            Err(err) => match *err {
                ureq::Error::Status(401, r) => {
                    let challenge = r.header("WWW-Authenticate").unwrap_or("").to_string();
                    if challenge.trim().starts_with("Basic")
                        && !use_basic
                        && (!username.is_empty() || !password.is_empty())
                    {
                        use_basic = true;
                        send("", true).map_err(|e| format!("HTTP error: {e}"))?
                    } else {
                        token = fetch_bearer_token(&agent, &challenge, &username, &password)?;
                        send(&token, false).map_err(|e| format!("HTTP error: {e}"))?
                    }
                }
                other => return Err(format!("HTTP error: {other}")),
            },
        };
        let mut buf = Vec::new();
        resp.into_reader()
            .read_to_end(&mut buf)
            .map_err(|e| format!("read response: {e}"))?;
        Ok(buf)
    };

    let accept_manifest = [
        OCI_INDEX_MEDIA,
        DOCKER_LIST_MEDIA,
        OCI_MANIFEST_MEDIA,
        DOCKER_MANIFEST_MEDIA,
    ]
    .join(", ");
    let mut body = do_get(&format!("{base_url}/manifests/{tag}"), &accept_manifest)?;

    if let Ok(idx) = serde_json::from_slice::<OciIndex>(&body)
        && !idx.manifests.is_empty()
    {
        let selected = idx
            .manifests
            .iter()
            .find(|item| {
                item.platform
                    .as_ref()
                    .is_some_and(|p| p.os == target_os && p.architecture == target_arch)
            })
            .map(|item| item.digest.clone())
            .ok_or_else(|| {
                format!("image {reference} has no manifest for {target_os}/{target_arch}")
            })?;
        body = do_get(
            &format!("{base_url}/manifests/{selected}"),
            &format!("{OCI_MANIFEST_MEDIA}, {DOCKER_MANIFEST_MEDIA}"),
        )?;
    }

    let manifest: OciManifest =
        serde_json::from_slice(&body).map_err(|e| format!("decode manifest: {e}"))?;
    let cache = oci_cache_root();

    let mut fetch_blob = |digest: &str| -> Result<Vec<u8>, String> {
        let hex_part = digest.trim_start_matches("sha256:");
        let cached_path = cache.join("blobs").join("sha256").join(hex_part);
        if let Ok(cached) = fs::read(&cached_path)
            && sha256_digest(&cached) == digest
        {
            return Ok(cached);
        }
        let data = do_get(&format!("{base_url}/blobs/{digest}"), "")?;
        if sha256_digest(&data) != digest {
            return Err(format!("blob {digest} failed sha256 verification"));
        }
        if let Some(parent) = cached_path.parent()
            && fs::create_dir_all(parent).is_ok()
        {
            let tmp = cached_path.with_extension("tmp");
            if fs::write(&tmp, &data).is_ok() {
                let _ = fs::rename(&tmp, &cached_path);
            }
        }
        Ok(data)
    };

    let cfg_bytes = fetch_blob(&manifest.config.digest)?;
    let cfg: OciImageConfig =
        serde_json::from_slice(&cfg_bytes).map_err(|e| format!("decode base config: {e}"))?;
    let mut layers = Vec::with_capacity(manifest.layers.len());
    for layer in &manifest.layers {
        let data = fetch_blob(&layer.digest)?;
        layers.push(OciLayerBlob {
            digest: layer.digest.clone(),
            media_type: layer.media_type.clone(),
            data,
        });
    }
    Ok((cfg, layers))
}

fn fetch_bearer_token(
    agent: &ureq::Agent,
    challenge: &str,
    username: &str,
    password: &str,
) -> Result<String, String> {
    let rest = challenge
        .trim()
        .strip_prefix("Bearer ")
        .ok_or_else(|| format!("unsupported registry auth {challenge:?}"))?;
    let mut params = HashMap::new();
    for part in rest.split(',') {
        if let Some((k, v)) = part.trim().split_once('=') {
            params.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    let realm = params
        .get("realm")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "registry auth challenge missing realm".to_string())?;
    let mut query = Vec::new();
    if let Some(svc) = params.get("service")
        && !svc.is_empty()
    {
        query.push(format!("service={svc}"));
    }
    if let Some(scope) = params.get("scope")
        && !scope.is_empty()
    {
        query.push(format!("scope={scope}"));
    }
    let token_url = if query.is_empty() {
        realm.clone()
    } else {
        format!("{realm}?{}", query.join("&"))
    };
    let mut req = agent.get(&token_url);
    if !username.is_empty() || !password.is_empty() {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
        req = req.set("Authorization", &format!("Basic {encoded}"));
    }
    let resp = req
        .call()
        .map_err(|e| format!("registry token request failed: {e}"))?;
    #[derive(Deserialize)]
    struct TokenPayload {
        #[serde(default)]
        token: String,
        #[serde(default)]
        access_token: String,
    }
    let payload: TokenPayload = resp
        .into_json()
        .map_err(|e| format!("decode registry token: {e}"))?;
    if !payload.token.is_empty() {
        Ok(payload.token)
    } else if !payload.access_token.is_empty() {
        Ok(payload.access_token)
    } else {
        Err("registry token response was empty".to_string())
    }
}

fn resolve_registry_auth(registry: &str) -> (String, String) {
    if let Ok(raw) = std::env::var("DOCKER_AUTH_CONFIG")
        && !raw.trim().is_empty()
        && let Some(creds) = lookup_docker_auth(raw.as_bytes(), registry)
    {
        return creds;
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
        && let Ok(data) = fs::read(PathBuf::from(home).join(".docker").join("config.json"))
        && let Some(creds) = lookup_docker_auth(&data, registry)
    {
        return creds;
    }
    if registry.eq_ignore_ascii_case("ghcr.io") {
        let user = std::env::var("GITHUB_ACTOR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "token".to_string());
        for key in ["GHCR_TOKEN", "GITHUB_TOKEN"] {
            if let Ok(tok) = std::env::var(key)
                && !tok.trim().is_empty()
            {
                return (user, tok.trim().to_string());
            }
        }
    }
    (String::new(), String::new())
}

fn lookup_docker_auth(data: &[u8], registry: &str) -> Option<(String, String)> {
    #[derive(Deserialize)]
    struct AuthEntry {
        #[serde(default)]
        auth: String,
        #[serde(default)]
        username: String,
        #[serde(default)]
        password: String,
    }
    #[derive(Deserialize)]
    struct DockerCfg {
        #[serde(default)]
        auths: HashMap<String, AuthEntry>,
    }
    let cfg: DockerCfg = serde_json::from_slice(data).ok()?;
    let mut candidates = vec![
        registry.to_string(),
        format!("https://{registry}"),
        format!("https://{registry}/v1/"),
        format!("http://{registry}"),
    ];
    if registry == "registry-1.docker.io" {
        candidates.extend([
            "https://index.docker.io/v1/".to_string(),
            "index.docker.io".to_string(),
            "docker.io".to_string(),
        ]);
    }
    for key in candidates {
        let Some(entry) = cfg.auths.get(&key) else {
            continue;
        };
        if !entry.username.is_empty() || !entry.password.is_empty() {
            return Some((entry.username.clone(), entry.password.clone()));
        }
        if !entry.auth.is_empty()
            && let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(&entry.auth)
            && let Ok(s) = String::from_utf8(decoded)
            && let Some((u, p)) = s.split_once(':')
        {
            return Some((u.to_string(), p.to_string()));
        }
    }
    None
}
