use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

pub const DEFAULT_BRIDGE_PORT: u16 = 17895;
pub const PROTOCOL_VERSION: &str = "0.3.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeSessionInfo {
    pub pid: u32,
    pub port: u16,
    pub protocol_version: String,
    pub started_unix_ms: u64,
    pub dll_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
}

impl RpcResponse {
    pub fn success(id: u64, result: Value) -> Self {
        Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn failure(id: u64, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(RpcError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
}

pub fn session_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("vrm-ctl");
            }
        }
        std::env::temp_dir().join("vrm-ctl")
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("Library")
                    .join("Application Support")
                    .join("vrm-ctl");
            }
        }
        std::env::temp_dir().join("vrm-ctl")
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("vrm-ctl");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".local")
                    .join("share")
                    .join("vrm-ctl");
            }
        }
        std::env::temp_dir().join("vrm-ctl")
    }
}

pub fn session_file_for_pid(pid: u32) -> PathBuf {
    session_dir().join(format!("session-{pid}.json"))
}

/// Parse a flexible color value:
/// - "#RGB", "#RGBA", "#RRGGBB", "#RRGGBBAA"
/// - [r, g, b] or [r, g, b, a] where values in 0.0..=1.0 (or 0..=255 if any > 1.0)
pub fn parse_rgba_color(val: &Value) -> Result<[f32; 4], String> {
    match val {
        Value::String(s) => parse_hex_color(s),
        Value::Array(arr) => {
            if arr.len() != 3 && arr.len() != 4 {
                return Err("color array must have 3 (RGB) or 4 (RGBA) numbers".into());
            }
            let mut nums = [1.0f32; 4];
            let mut max_val = 0.0f32;
            for (i, item) in arr.iter().enumerate() {
                let v = item
                    .as_f64()
                    .ok_or_else(|| "color component must be a finite number".to_string())?
                    as f32;
                if !v.is_finite() || v < 0.0 {
                    return Err("color component must be >= 0 and finite".into());
                }
                if v > max_val {
                    max_val = v;
                }
                nums[i] = v;
            }
            if max_val > 1.0 {
                if max_val > 255.0 {
                    return Err("color component exceeds 255".into());
                }
                nums[0] /= 255.0;
                nums[1] /= 255.0;
                nums[2] /= 255.0;
                if arr.len() == 4 {
                    nums[3] /= 255.0;
                }
            }
            Ok(nums)
        }
        _ => Err("color must be a hex string (e.g. \"#FF6B8A\") or RGBA array [r, g, b, a]".into()),
    }
}

pub fn parse_hex_color(s: &str) -> Result<[f32; 4], String> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    let expand = |b: u8| -> Result<u8, String> {
        let d = (b as char)
            .to_digit(16)
            .ok_or_else(|| format!("invalid hex digit in color '{s}'"))? as u8;
        Ok((d << 4) | d)
    };
    let byte = |pair: &str| -> Result<u8, String> {
        u8::from_str_radix(pair, 16).map_err(|_| format!("invalid hex color '{s}'"))
    };
    let bytes = hex.as_bytes();
    let (r, g, b, a) = match bytes.len() {
        3 => (expand(bytes[0])?, expand(bytes[1])?, expand(bytes[2])?, 255),
        4 => (
            expand(bytes[0])?,
            expand(bytes[1])?,
            expand(bytes[2])?,
            expand(bytes[3])?,
        ),
        6 => (byte(&hex[0..2])?, byte(&hex[2..4])?, byte(&hex[4..6])?, 255),
        8 => (
            byte(&hex[0..2])?,
            byte(&hex[2..4])?,
            byte(&hex[4..6])?,
            byte(&hex[6..8])?,
        ),
        _ => return Err(format!("invalid hex color length '{s}' (expected #RGB, #RRGGBB, or #RRGGBBAA)")),
    };
    Ok([
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    ])
}

pub fn rgba_to_hex(rgba: [f32; 4]) -> String {
    let conv = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b, a) = (conv(rgba[0]), conv(rgba[1]), conv(rgba[2]), conv(rgba[3]));
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

static PRESET_LABELS: OnceLock<HashMap<String, String>> = OnceLock::new();
static I18N_EN: OnceLock<HashMap<String, String>> = OnceLock::new();

/// Load an optional user-supplied JSON label map from an environment variable path
/// or from `%LOCALAPPDATA%\vrm-ctl\assets\<filename>`.
/// No VRoid Studio localization tables or preset catalogs are bundled in this repository.
fn load_optional_json_map(env_var: &str, filename: &str) -> HashMap<String, String> {
    let mut candidates = Vec::new();
    if let Ok(p) = std::env::var(env_var) {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    let dir = session_dir();
    candidates.push(dir.join("assets").join(filename));
    candidates.push(dir.join(filename));

    for path in candidates {
        if let Ok(content) = std::fs::read_to_string(&path) {
            let clean = content.strip_prefix('\u{feff}').unwrap_or(&content);
            if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(clean) {
                return map;
            }
        }
    }
    HashMap::new()
}

pub fn preset_label(resource_name: &str) -> Option<&'static str> {
    let map = PRESET_LABELS
        .get_or_init(|| load_optional_json_map("VRM_CTL_PRESET_LABELS_JSON", "preset_labels.json"));
    map.get(resource_name).map(|s| s.as_str())
}

pub fn en_label_for_key(translation_key: &str) -> Option<&'static str> {
    let map = I18N_EN.get_or_init(|| load_optional_json_map("VRM_CTL_I18N_JSON", "i18n_en.json"));
    map.get(translation_key).map(|s| s.as_str())
}

pub fn humanize_camel_case(ident: &str) -> String {
    let trimmed = ident
        .rsplit('.')
        .next()
        .unwrap_or(ident)
        .trim_start_matches('_');
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len() + 8);
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            continue;
        }
        if i > 0 {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).map(|c| c.is_ascii_lowercase()).unwrap_or(false);
            let split = (prev.is_ascii_lowercase() && (ch.is_ascii_uppercase() || ch.is_ascii_digit()))
                || (prev.is_ascii_digit() && ch.is_ascii_alphabetic())
                || (prev.is_ascii_uppercase() && ch.is_ascii_uppercase() && next_is_lower);
            if split && !out.ends_with(' ') {
                out.push(' ');
            }
        }
        if out.is_empty() || out.ends_with(' ') {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

/// Resolve an English label from a VRoid underlying parameter key (e.g. `NoseWingScaleX`,
/// `BlendShape.N00_Face.N00.Eye.CloseL`, or combined `NegKey|PosKey`), independent of VRoid UI language.
pub fn en_label_for_param_key(param_key: &str) -> Option<String> {
    let raw = param_key.trim();
    if raw.is_empty() {
        return None;
    }
    let lookup_single = |k: &str| -> Option<&'static str> {
        if let Some(s) = en_label_for_key(k) {
            return Some(s);
        }
        let tail = k.rsplit('.').next().unwrap_or(k);
        let full = format!("Main.ModelEditor.Category.ParameterModel.name.{tail}");
        if let Some(s) = en_label_for_key(&full) {
            return Some(s);
        }
        None
    };

    if let Some((neg, pos)) = raw.split_once('|') {
        let neg_en = lookup_single(neg)
            .map(|s| s.to_string())
            .unwrap_or_else(|| humanize_camel_case(neg));
        let pos_en = lookup_single(pos)
            .map(|s| s.to_string())
            .unwrap_or_else(|| humanize_camel_case(pos));
        if neg_en.eq_ignore_ascii_case(&pos_en) {
            return Some(pos_en);
        }
        return Some(format!("{neg_en} / {pos_en}"));
    }

    if let Some(s) = lookup_single(raw) {
        return Some(s.to_string());
    }
    let human = humanize_camel_case(raw);
    if human.is_empty() {
        None
    } else {
        Some(human)
    }
}

/// Returns true if a file path appears to live inside a temporary, scratch, or staging directory
/// that should NOT pollute VRoid Studio's persistent Start Screen recent-models list by default.
pub fn is_ephemeral_path(path: &str) -> bool {
    let norm = path.replace('/', "\\").to_ascii_lowercase();
    norm.contains("\\temp\\")
        || norm.contains("\\tmp\\")
        || norm.contains("\\scratch\\")
        || norm.contains("\\staging\\")
        || norm.contains("\\appdata\\local\\temp\\")
        || norm.contains("\\var\\folders\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_color_parsing() {
        let c = parse_rgba_color(&json!("#FF8000")).unwrap();
        assert!((c[0] - 1.0).abs() < 1e-4);
        assert!((c[1] - 128.0 / 255.0).abs() < 1e-4);
        assert!((c[2] - 0.0).abs() < 1e-4);
        assert!((c[3] - 1.0).abs() < 1e-4);
        assert_eq!(rgba_to_hex(c), "#FF8000");

        let c2 = parse_rgba_color(&json!([0.2, 0.4, 0.6, 0.8])).unwrap();
        assert!((c2[3] - 0.8).abs() < 1e-4);
    }

    #[test]
    fn test_label_humanization_and_ephemeral_paths() {
        assert_eq!(
            en_label_for_param_key("EyeScaleX").as_deref(),
            Some("Eye Scale X")
        );
        assert_eq!(
            en_label_for_param_key("NoseWingScaleX").as_deref(),
            Some("Nose Wing Scale X")
        );
        assert_eq!(
            en_label_for_param_key("EyeCloseL|EyeOpenL").as_deref(),
            Some("Eye Close L / Eye Open L")
        );
        assert!(is_ephemeral_path(
            r"C:\Users\example\Temp\job\stage1.vroid"
        ));
        assert!(is_ephemeral_path(
            "/var/folders/ab/cdef1234/T/vrm-test/stage1.vroid"
        ));
        assert!(is_ephemeral_path(
            "/private/var/folders/ab/cdef1234/T/stage1.vroid"
        ));
        assert!(is_ephemeral_path("/tmp/stage1.vroid"));
        assert!(!is_ephemeral_path(
            r"C:\Users\example\Models\character_final.vroid"
        ));
        assert!(!is_ephemeral_path(
            "/Users/example/Models/character_final.vroid"
        ));
    }
}
