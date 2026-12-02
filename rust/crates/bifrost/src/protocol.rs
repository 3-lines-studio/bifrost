use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Shared wire schema version matching Go's `internal/protocol.Schema`.
pub const SCHEMA: u32 = 5;

pub const DEFAULT_MAX_PROPS_BYTES: usize = 2 << 20;
pub const DEFAULT_MAX_HEAD_BYTES: usize = 64 << 10;
pub const DEFAULT_MAX_FRAME_BYTES: usize = 16 << 20;
pub const DEFAULT_MAX_MARKDOWN_BYTES: usize = 4 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spec {
    pub schema: u32,
    pub framework: String,
    pub routes: Vec<RouteSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteSpec {
    pub pattern: String,
    pub view: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub navigation: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribeResult {
    pub spec: Spec,
    pub spec_hash: String,
    pub source_root: String,
    pub limits: RuntimeLimits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLimits {
    pub max_props_bytes: usize,
    pub max_head_bytes: usize,
    pub max_frame_bytes: usize,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            max_props_bytes: DEFAULT_MAX_PROPS_BYTES,
            max_head_bytes: DEFAULT_MAX_HEAD_BYTES,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateResult {
    pub spec_hash: String,
    pub limits: RuntimeLimits,
    pub pages: Vec<GeneratedPage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedPage {
    pub pattern: String,
    pub path: String,
    pub props: Box<serde_json::value::RawValue>,
    pub document: DocumentAttributes,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentAttributes {
    pub lang: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub class: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dir: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub nonce: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Toolchain {
    #[serde(default)]
    pub bifrost: String,
    #[serde(default)]
    pub bun: String,
    #[serde(default)]
    pub vite: String,
    #[serde(default)]
    pub view: String,
    #[serde(default)]
    pub view_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema: u32,
    pub spec_hash: String,
    pub build_id: String,
    #[serde(default)]
    pub toolchain: Toolchain,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<FileRef>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub runtime_kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asset_base: String,
    pub views: Vec<BuiltView>,
    pub routes: Vec<BuiltRoute>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_files: Vec<FileRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public: Vec<PublicAsset>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub encoded: Vec<EncodedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicAsset {
    pub url: String,
    pub file: FileRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltView {
    pub id: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub mode: String,
    pub client: AssetSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerAssets>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerAssets {
    pub entry: FileRef,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<FileRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetSet {
    pub entry: FileRef,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub styles: Vec<FileRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<FileRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltRoute {
    pub pattern: String,
    pub kind: String,
    pub view_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<Document>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    pub path: String,
    pub file: FileRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub props: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    pub document: DocumentAttributes,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncodedFile {
    pub path: String,
    pub encoding: String,
    pub file: FileRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRef {
    pub path: String,
    pub hash: String,
    pub size: i64,
}

/// Computes the canonical `Spec` (sorted by pattern) and its SHA-256 hex digest,
/// matching Go's `makeBuildSpec` byte-for-byte.
pub fn make_build_spec(
    framework: &str,
    mut routes: Vec<RouteSpec>,
) -> Result<(Spec, String), serde_json::Error> {
    routes.sort_by(|a, b| a.pattern.cmp(&b.pattern));
    let spec = Spec {
        schema: SCHEMA,
        framework: framework.to_string(),
        routes,
    };
    let encoded = serde_json::to_vec(&spec)?;
    let hash = hex::encode(Sha256::digest(&encoded));
    Ok((spec, hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_hash_matches_go_json_layout() {
        let (spec, hash) = make_build_spec(
            "svelte",
            vec![
                RouteSpec {
                    pattern: "/about".into(),
                    view: "pages/about.svelte".into(),
                    kind: "static".into(),
                    navigation: false,
                },
                RouteSpec {
                    pattern: "/".into(),
                    view: "pages/home.svelte".into(),
                    kind: "server".into(),
                    navigation: false,
                },
            ],
        )
        .unwrap();
        let json = serde_json::to_string(&spec).unwrap();
        assert_eq!(
            json,
            r#"{"schema":5,"framework":"svelte","routes":[{"pattern":"/","view":"pages/home.svelte","kind":"server"},{"pattern":"/about","view":"pages/about.svelte","kind":"static"}]}"#
        );
        assert_eq!(hash.len(), 64);
    }
}
