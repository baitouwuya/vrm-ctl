use super::textures::{inspect_png_bytes, TextureMetrics};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
struct Transform {
    position: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
}

pub(crate) fn parse_vrm_glb(path: &Path) -> Result<Value> {
    let bytes =
        fs::read(path).with_context(|| format!("Failed to read VRM '{}'.", path.display()))?;
    if bytes.len() < 12 || &bytes[0..4] != b"glTF" {
        bail!("VRM file '{}' does not have a GLB header", path.display());
    }
    let version = read_u32(&bytes, 4)?;
    let total_len = read_u32(&bytes, 8)? as usize;
    if total_len > bytes.len() {
        bail!(
            "VRM GLB declares length {total_len}, but file has {} bytes",
            bytes.len()
        );
    }
    let mut cursor = 12usize;
    let mut json_chunk = None;
    let mut bin_chunk: Option<&[u8]> = None;
    while cursor + 8 <= total_len {
        let len = read_u32(&bytes, cursor)? as usize;
        let kind = read_u32(&bytes, cursor + 4)?;
        cursor += 8;
        if cursor + len > total_len {
            bail!("VRM GLB chunk exceeds declared file length");
        }
        if kind == 0x4e4f_534a && json_chunk.is_none() {
            json_chunk = Some(&bytes[cursor..cursor + len]);
        } else if kind == 0x004e_4942 && bin_chunk.is_none() {
            bin_chunk = Some(&bytes[cursor..cursor + len]);
        }
        cursor += len;
    }
    let json_chunk = json_chunk.ok_or_else(|| anyhow!("VRM GLB has no JSON chunk"))?;
    let root: Value = serde_json::from_slice(json_chunk).context("Invalid VRM GLB JSON chunk")?;
    let extensions = root.get("extensions").unwrap_or(&Value::Null);
    let vrm_version = if extensions.get("VRMC_vrm").is_some() {
        "1.0"
    } else if extensions.get("VRM").is_some() {
        "0.x"
    } else if version == 2 {
        "glTF 2.0"
    } else {
        "glTF"
    };
    let bones = humanoid_bones(&root);
    let t_pose = inspect_t_pose(&root);
    let mesh_names: Vec<String> = root
        .get("meshes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|m| m.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let materials = inspect_vrm_materials(&root, bin_chunk);
    Ok(json!({
        "path": path,
        "glb_version": version,
        "vrm_version": vrm_version,
        "humanoid_bone_count": bones.len(),
        "mesh_count": root.get("meshes").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
        "mesh_names": mesh_names,
        "material_count": root.get("materials").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
        "materials": materials,
        "t_pose": t_pose,
    }))
}

fn inspect_vrm_materials(root: &Value, bin_chunk: Option<&[u8]>) -> Vec<Value> {
    let materials = match root.get("materials").and_then(Value::as_array) {
        Some(items) => items,
        None => return Vec::new(),
    };
    let textures = root
        .get("textures")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let images = root
        .get("images")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let buffer_views = root
        .get("bufferViews")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut image_metrics_cache: HashMap<usize, Option<TextureMetrics>> = HashMap::new();
    let mut reports = Vec::with_capacity(materials.len());
    for (mat_index, material) in materials.iter().enumerate() {
        let name = material
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let alpha_mode = material
            .get("alphaMode")
            .and_then(Value::as_str)
            .unwrap_or("OPAQUE")
            .to_string();
        let image_index = material
            .get("pbrMetallicRoughness")
            .and_then(|pbr| pbr.get("baseColorTexture"))
            .and_then(|tex| tex.get("index"))
            .and_then(Value::as_u64)
            .and_then(|ti| textures.get(ti as usize))
            .and_then(|tex| tex.get("source"))
            .and_then(Value::as_u64)
            .map(|i| i as usize);

        let metrics_val = if let (Some(img_idx), Some(bin)) = (image_index, bin_chunk) {
            let cached = image_metrics_cache.entry(img_idx).or_insert_with(|| {
                let image = images.get(img_idx)?;
                let bv_idx = image.get("bufferView").and_then(Value::as_u64)? as usize;
                let view = buffer_views.get(bv_idx)?;
                let start = view.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
                let len = view.get("byteLength").and_then(Value::as_u64)? as usize;
                let slice = bin.get(start..start.checked_add(len)?)?;
                // Only decode PNG images (magic bytes: 89 50 4E 47 0D 0A 1A 0A)
                if !slice.starts_with(b"\x89PNG\r\n\x1a\n") {
                    return None;
                }
                inspect_png_bytes(slice).ok()
            });
            cached.as_ref().map(TextureMetrics::to_value).unwrap_or(Value::Null)
        } else {
            Value::Null
        };

        reports.push(json!({
            "index": mat_index,
            "name": name,
            "alpha_mode": alpha_mode,
            "image_index": image_index,
            "metrics": metrics_val,
        }));
    }
    reports
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow!("Truncated GLB header"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn inspect_t_pose(root: &Value) -> Value {
    let bones = humanoid_bones(root);
    let names = [
        "leftShoulder",
        "leftUpperArm",
        "leftLowerArm",
        "leftHand",
        "rightShoulder",
        "rightUpperArm",
        "rightLowerArm",
        "rightHand",
    ];
    let missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| !bones.contains_key(*name))
        .collect();
    if !missing.is_empty() {
        return json!({
            "horizontal_alignment": false,
            "missing_bones": missing,
            "reason": "humanoid bone mapping is incomplete",
        });
    }
    let nodes = root
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut cache = HashMap::new();
    let mut segments = Vec::new();
    let mut horizontal = true;
    for side in ["left", "right"] {
        let chain = [
            format!("{side}Shoulder"),
            format!("{side}UpperArm"),
            format!("{side}LowerArm"),
            format!("{side}Hand"),
        ];
        for pair in chain.windows(2) {
            let Some(&from) = bones.get(&pair[0]) else {
                continue;
            };
            let Some(&to) = bones.get(&pair[1]) else {
                continue;
            };
            let a = node_transform(from, &nodes, &mut cache, &mut HashSet::new());
            let b = node_transform(to, &nodes, &mut cache, &mut HashSet::new());
            let vector = [
                b.position[0] - a.position[0],
                b.position[1] - a.position[1],
                b.position[2] - a.position[2],
            ];
            let length =
                (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]).sqrt();
            let direction = if length > 1e-5 {
                [vector[0] / length, vector[1] / length, vector[2] / length]
            } else {
                rotate_vector(a.rotation, [1.0, 0.0, 0.0])
            };
            let is_horizontal = direction[0].abs() >= direction[1].abs() * 1.5
                && direction[0].abs() >= direction[2].abs() * 1.5;
            horizontal &= is_horizontal;
            segments.push(json!({
                "from": pair[0],
                "to": pair[1],
                "direction": direction,
                "horizontal": is_horizontal,
            }));
        }
    }
    json!({
        "horizontal_alignment": horizontal,
        "missing_bones": [],
        "segments": segments,
        "reason": if horizontal { "arm chains are approximately horizontal" } else { "one or more arm chains are not approximately horizontal" },
    })
}

fn humanoid_bones(root: &Value) -> HashMap<String, usize> {
    let mut result = HashMap::new();
    let extensions = root.get("extensions").unwrap_or(&Value::Null);
    let humanoid = extensions
        .get("VRM")
        .and_then(|v| v.get("humanoid"))
        .or_else(|| extensions.get("VRMC_vrm").and_then(|v| v.get("humanoid")))
        .and_then(|v| v.get("humanBones"));
    if let Some(items) = humanoid.and_then(Value::as_array) {
        for item in items {
            if let (Some(name), Some(node)) = (
                item.get("bone").and_then(Value::as_str),
                item.get("node").and_then(Value::as_u64),
            ) {
                result.insert(name.to_string(), node as usize);
            }
        }
    } else if let Some(items) = humanoid.and_then(Value::as_object) {
        for (name, item) in items {
            let node = item
                .get("node")
                .and_then(Value::as_u64)
                .or_else(|| item.as_u64());
            if let Some(node) = node {
                result.insert(name.clone(), node as usize);
            }
        }
    }
    result
}

fn node_transform(
    index: usize,
    nodes: &[Value],
    cache: &mut HashMap<usize, Transform>,
    visiting: &mut HashSet<usize>,
) -> Transform {
    if let Some(transform) = cache.get(&index) {
        return transform.clone();
    }
    if index >= nodes.len() || !visiting.insert(index) {
        return Transform {
            position: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        };
    }
    let node = &nodes[index];
    let local_position = read_vec3(node.get("translation"), [0.0, 0.0, 0.0]);
    let local_rotation = read_vec4(node.get("rotation"), [0.0, 0.0, 0.0, 1.0]);
    let local_scale = read_vec3(node.get("scale"), [1.0, 1.0, 1.0]);
    let transform = if let Some(parent) = find_parent(index, nodes) {
        let parent_transform = node_transform(parent, nodes, cache, visiting);
        let scaled = [
            local_position[0] * parent_transform.scale[0],
            local_position[1] * parent_transform.scale[1],
            local_position[2] * parent_transform.scale[2],
        ];
        let rotated = rotate_vector(parent_transform.rotation, scaled);
        Transform {
            position: [
                parent_transform.position[0] + rotated[0],
                parent_transform.position[1] + rotated[1],
                parent_transform.position[2] + rotated[2],
            ],
            rotation: multiply_quaternion(parent_transform.rotation, local_rotation),
            scale: [
                parent_transform.scale[0] * local_scale[0],
                parent_transform.scale[1] * local_scale[1],
                parent_transform.scale[2] * local_scale[2],
            ],
        }
    } else {
        Transform {
            position: local_position,
            rotation: local_rotation,
            scale: local_scale,
        }
    };
    visiting.remove(&index);
    cache.insert(index, transform.clone());
    transform
}

fn find_parent(index: usize, nodes: &[Value]) -> Option<usize> {
    nodes.iter().enumerate().find_map(|(parent, node)| {
        node.get("children")
            .and_then(Value::as_array)
            .and_then(|children| {
                children
                    .iter()
                    .any(|child| child.as_u64() == Some(index as u64))
                    .then_some(parent)
            })
    })
}

fn read_vec3(value: Option<&Value>, default: [f32; 3]) -> [f32; 3] {
    let Some(items) = value.and_then(Value::as_array) else {
        return default;
    };
    [
        items
            .first()
            .and_then(Value::as_f64)
            .unwrap_or(default[0] as f64) as f32,
        items
            .get(1)
            .and_then(Value::as_f64)
            .unwrap_or(default[1] as f64) as f32,
        items
            .get(2)
            .and_then(Value::as_f64)
            .unwrap_or(default[2] as f64) as f32,
    ]
}

fn read_vec4(value: Option<&Value>, default: [f32; 4]) -> [f32; 4] {
    let Some(items) = value.and_then(Value::as_array) else {
        return default;
    };
    [
        items
            .first()
            .and_then(Value::as_f64)
            .unwrap_or(default[0] as f64) as f32,
        items
            .get(1)
            .and_then(Value::as_f64)
            .unwrap_or(default[1] as f64) as f32,
        items
            .get(2)
            .and_then(Value::as_f64)
            .unwrap_or(default[2] as f64) as f32,
        items
            .get(3)
            .and_then(Value::as_f64)
            .unwrap_or(default[3] as f64) as f32,
    ]
}

fn multiply_quaternion(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn rotate_vector(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let qv = [q[0], q[1], q[2]];
    let uv = [
        qv[1] * v[2] - qv[2] * v[1],
        qv[2] * v[0] - qv[0] * v[2],
        qv[0] * v[1] - qv[1] * v[0],
    ];
    let uuv = [
        qv[1] * uv[2] - qv[2] * uv[1],
        qv[2] * uv[0] - qv[0] * uv[2],
        qv[0] * uv[1] - qv[1] * uv[0],
    ];
    [
        v[0] + 2.0 * (q[3] * uv[0] + uuv[0]),
        v[1] + 2.0 * (q[3] * uv[1] + uuv[1]),
        v[2] + 2.0 * (q[3] * uv[2] + uuv[2]),
    ]
}

