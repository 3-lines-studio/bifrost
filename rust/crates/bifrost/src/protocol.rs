use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub framework: String,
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub views: BTreeMap<String, String>,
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub framework: String,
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

/// Computes lowercase hex SHA-256 (FIPS 180-4) with zero external dependencies.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((data.len() + 9 + 63) & !63);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, val) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(val);
        }
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for word in h {
        for byte in word.to_be_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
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
    let hash = sha256_hex(&encoded);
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
                    framework: String::new(),
                    navigation: false,
                },
                RouteSpec {
                    pattern: "/".into(),
                    view: "pages/home.svelte".into(),
                    kind: "server".into(),
                    framework: String::new(),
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

    #[test]
    fn mixed_framework_spec_json_layout() {
        let (spec, _) = make_build_spec(
            "react",
            vec![
                RouteSpec {
                    pattern: "/about".into(),
                    view: ".bifrost/views/page-0.ts".into(),
                    kind: "server".into(),
                    framework: "svelte".into(),
                    navigation: true,
                },
                RouteSpec {
                    pattern: "/{$}".into(),
                    view: ".bifrost/views/page-1.tsx".into(),
                    kind: "server".into(),
                    framework: String::new(),
                    navigation: true,
                },
            ],
        )
        .unwrap();
        let json = serde_json::to_string(&spec).unwrap();
        assert_eq!(
            json,
            r#"{"schema":5,"framework":"react","routes":[{"pattern":"/about","view":".bifrost/views/page-0.ts","kind":"server","framework":"svelte","navigation":true},{"pattern":"/{$}","view":".bifrost/views/page-1.tsx","kind":"server","navigation":true}]}"#
        );
    }
}
