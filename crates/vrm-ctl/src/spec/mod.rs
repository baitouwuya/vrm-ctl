pub mod audit;
pub mod textures;
pub mod vrm_glb;
pub mod workflow;

pub use audit::audit_character;
pub use textures::{export_texture_slot, import_texture_slot, make_transparent_texture};
pub use workflow::apply_spec;

use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) struct TempFiles {
    paths: Vec<PathBuf>,
}

impl TempFiles {
    pub(crate) fn new() -> Self {
        Self { paths: Vec::new() }
    }

    pub(crate) fn path(&mut self, suffix: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "vrm-ctl-{}-{stamp}-{id}.{suffix}",
            std::process::id()
        ));
        self.paths.push(path.clone());
        path
    }
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn attach_expected_model(mut params: Value, expected_model: Option<&str>) -> Value {
    if let Some(token) = expected_model.filter(|token| !token.is_empty()) {
        if let Some(obj) = params.as_object_mut() {
            obj.insert("expected_model".into(), json!(token));
        }
    }
    params
}


#[cfg(test)]
mod tests {
    use super::audit::apply_audit_assertions;
    use super::textures::{
        expand_texture_steps, inspect_png_file, select_single_texture_by_slot,
        texture_matches_category, write_rgba_png, TextureSpecOp,
    };
    use super::vrm_glb::parse_vrm_glb;
    use super::workflow::{expand_param_batches, validate_spec, CharacterSpec};
    use super::TempFiles;
    use serde_json::{json, Map, Value};
    use std::collections::HashSet;
    use std::fs::{self, File};
    use std::io::Write;
    #[test]
    fn transparent_png_generation_and_alpha_inspection() {
        let mut temp = TempFiles::new();
        let path = temp.path("png");
        write_rgba_png(&path, 2, 3, &[0; 24]).unwrap();
        let metrics = inspect_png_file(&path).unwrap();
        assert_eq!(metrics.width, 2);
        assert_eq!(metrics.height, 3);
        assert!(metrics.is_fully_transparent());
        assert_eq!(metrics.non_zero_alpha_ratio, 0.0);
    }

    #[test]
    fn spec_json_deserializes_and_rejects_empty_workflow() {
        let spec: CharacterSpec = serde_json::from_value(json!({
            "source": "current",
            "presets": [{ "action": "clear_preset", "preset_id": "clothing/Tops/none" }],
            "allow_overdrive": true,
            "height_cm": 158.0,
            "audit": { "assert_transparent": ["InnerTop"] }
        }))
        .unwrap();
        assert_eq!(spec.presets.len(), 1);
        assert!(spec.allow_overdrive);
        assert_eq!(spec.height_cm, Some(158.0));

        let empty: CharacterSpec = serde_json::from_value(json!({})).unwrap();
        assert!(validate_spec(&empty).is_err());
    }

    #[test]
    fn synthetic_glb_vrm_t_pose_parser() {
        let mut root = json!({
            "asset": { "version": "2.0" },
            "extensions": { "VRMC_vrm": { "humanoid": { "humanBones": {} } } },
            "meshes": [{}],
            "materials": [{}],
            "nodes": []
        });
        let mut bones = Map::new();
        let mut nodes = Vec::new();
        for (name, translation) in [
            ("leftShoulder", [0.0, 0.0, 0.0]),
            ("leftUpperArm", [0.4, 0.0, 0.0]),
            ("leftLowerArm", [0.4, 0.0, 0.0]),
            ("leftHand", [0.4, 0.0, 0.0]),
            ("rightShoulder", [0.0, 0.0, 0.0]),
            ("rightUpperArm", [-0.4, 0.0, 0.0]),
            ("rightLowerArm", [-0.4, 0.0, 0.0]),
            ("rightHand", [-0.4, 0.0, 0.0]),
        ] {
            let index = nodes.len();
            bones.insert(name.into(), json!({ "node": index }));
            nodes.push(json!({ "translation": translation }));
        }
        root["extensions"]["VRMC_vrm"]["humanoid"]["humanBones"] = Value::Object(bones);
        root["nodes"] = Value::Array(nodes);
        let json_bytes = serde_json::to_vec(&root).unwrap();
        let padded = (4 - json_bytes.len() % 4) % 4;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        let total_len = 12 + 8 + json_bytes.len() + padded;
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total_len as u32).to_le_bytes());
        bytes.extend_from_slice(&((json_bytes.len() + padded) as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4e4f_534au32.to_le_bytes());
        bytes.extend_from_slice(&json_bytes);
        bytes.resize(bytes.len() + padded, b' ');
        let path = std::env::temp_dir().join(format!("vrm-ctl-test-{}.vrm", std::process::id()));
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        let parsed = parse_vrm_glb(&path).unwrap();
        let _ = fs::remove_file(path);
        assert_eq!(parsed["vrm_version"], "1.0");
        assert_eq!(parsed["mesh_count"], 1);
        assert_eq!(
            parsed["t_pose"]["horizontal_alignment"].as_bool(),
            Some(true)
        );
        assert_eq!(parsed["humanoid_bone_count"], 8);
    }

    #[test]
    fn texture_matching_excludes_skin_alpha_mask_by_default() {
        let clothing = json!({
            "slot": "InnerTop",
            "transferable_type": "InnerTop",
            "transferable_id": "aaa.transferable"
        });
        let skin_mask = json!({
            "slot": "InnerTop",
            "transferable_type": "AdditionalClothingSkinAlphaMask",
            "transferable_id": "bbb.transferable"
        });

        let wanted_slot: HashSet<String> = ["innertop".to_string()].into_iter().collect();
        assert!(texture_matches_category(&clothing, &wanted_slot, false));
        assert!(!texture_matches_category(&skin_mask, &wanted_slot, false));
        assert!(texture_matches_category(&skin_mask, &wanted_slot, true));

        let wanted_explicit_id: HashSet<String> = ["bbb.transferable".to_string()].into_iter().collect();
        assert!(texture_matches_category(&skin_mask, &wanted_explicit_id, false));

        let wanted_explicit_type: HashSet<String> =
            ["additionalclothingskinalphamask".to_string()].into_iter().collect();
        assert!(texture_matches_category(&skin_mask, &wanted_explicit_type, false));
    }

    #[test]
    fn expand_param_batches_supports_multi_domain_shapes() {
        // Array of domain blocks
        let arr_batches = expand_param_batches(
            json!([
                { "domain": "body", "changes": [{ "id": "body/WholeBody/003", "value": 0.2 }] },
                { "domain": "face", "changes": [{ "id": "face/EyeSet/000", "value": 0.34 }], "allow_overdrive": true }
            ]),
            false,
        )
        .unwrap();
        assert_eq!(arr_batches.len(), 2);
        assert_eq!(arr_batches[0]["domain"], "body");
        assert_eq!(arr_batches[0]["allow_overdrive"], false);
        assert_eq!(arr_batches[1]["domain"], "face");
        assert_eq!(arr_batches[1]["allow_overdrive"], true);

        // Domain-keyed object
        let map_batches = expand_param_batches(
            json!({
                "face": { "face/EyeSet/000": 0.3 },
                "body": [{ "id": "body/WholeBody/003", "value": 0.2 }]
            }),
            true,
        )
        .unwrap();
        assert_eq!(map_batches.len(), 2);
        assert_eq!(map_batches[0]["domain"], "body");
        assert_eq!(map_batches[1]["domain"], "face");

        // Mixed prefixed keys in bare map
        let mixed_batches = expand_param_batches(
            json!({
                "body/WholeBody/003": 0.2,
                "face/EyeSet/000": 0.3
            }),
            false,
        )
        .unwrap();
        assert_eq!(mixed_batches.len(), 2);
    }

    #[test]
    fn validate_spec_accepts_apply_preset_alias() {
        let spec: CharacterSpec = serde_json::from_value(json!({
            "source": "current",
            "presets": [
                { "action": "apply_preset", "preset_id": "face/EyeSet/000" },
                { "action": "clear_preset", "preset_id": "clothing/Tops/none" }
            ]
        }))
        .unwrap();
        validate_spec(&spec).unwrap();
    }

    #[test]
    fn synthetic_glb_vrm_material_opacity_and_assertions() {
        let mut temp = TempFiles::new();
        let opaque_path = temp.path("png");
        let trans_path = temp.path("png");
        write_rgba_png(&opaque_path, 2, 2, &[240, 210, 200, 255].repeat(4)).unwrap();
        write_rgba_png(&trans_path, 2, 2, &[0, 0, 0, 0].repeat(4)).unwrap();
        let opaque_png = fs::read(&opaque_path).unwrap();
        let trans_png = fs::read(&trans_path).unwrap();

        let mut bin = Vec::new();
        let off0 = bin.len();
        bin.extend_from_slice(&opaque_png);
        let off1 = bin.len();
        bin.extend_from_slice(&trans_png);
        let bin_pad = (4 - bin.len() % 4) % 4;
        bin.resize(bin.len() + bin_pad, 0);

        let root = json!({
            "asset": { "version": "2.0" },
            "extensions": { "VRMC_vrm": { "humanoid": { "humanBones": {} } } },
            "meshes": [{ "name": "Body" }, { "name": "Face" }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": off0, "byteLength": opaque_png.len() },
                { "buffer": 0, "byteOffset": off1, "byteLength": trans_png.len() }
            ],
            "images": [
                { "bufferView": 0, "mimeType": "image/png" },
                { "bufferView": 1, "mimeType": "image/png" }
            ],
            "textures": [
                { "source": 0 },
                { "source": 1 }
            ],
            "materials": [
                {
                    "name": "N00_000_00_Body_00_SKIN",
                    "alphaMode": "MASK",
                    "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } }
                },
                {
                    "name": "N00_001_01_Tops_01_CLOTH",
                    "alphaMode": "BLEND",
                    "pbrMetallicRoughness": { "baseColorTexture": { "index": 1 } }
                }
            ],
            "nodes": []
        });
        let json_bytes = serde_json::to_vec(&root).unwrap();
        let json_pad = (4 - json_bytes.len() % 4) % 4;
        let total_len = 12 + 8 + json_bytes.len() + json_pad + 8 + bin.len();
        let mut glb = Vec::new();
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&((json_bytes.len() + json_pad) as u32).to_le_bytes());
        glb.extend_from_slice(&0x4e4f_534au32.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.resize(glb.len() + json_pad, b' ');
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004e_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);

        let vrm_path = temp.path("vrm");
        fs::write(&vrm_path, &glb).unwrap();
        let parsed = parse_vrm_glb(&vrm_path).unwrap();
        assert_eq!(parsed["mesh_names"], json!(["Body", "Face"]));
        assert_eq!(parsed["materials"][0]["metrics"]["is_fully_opaque"], true);
        assert_eq!(parsed["materials"][1]["metrics"]["is_fully_transparent"], true);

        let mut audit = json!({ "passed": true, "failures": [], "textures": [], "vrm": parsed });
        apply_audit_assertions(&mut audit, &json!({ "assert_vrm_opaque": ["Body"] })).unwrap();
        assert_eq!(audit["passed"], true);

        let mut audit_fail = json!({ "passed": true, "failures": [], "textures": [], "vrm": audit["vrm"] });
        apply_audit_assertions(&mut audit_fail, &json!({ "assert_vrm_opaque": ["Tops"] })).unwrap();
        assert_eq!(audit_fail["passed"], false);
    }

    #[test]
    fn select_single_texture_by_slot_resolves_and_protects_skin_masks() {
        let textures = vec![
            json!({
                "slot": "InnerTop",
                "transferable_type": "InnerTop",
                "transferable_id": "t-inner.transferable",
                "image_id": "img-inner",
                "layers": [{ "node_id": "node-inner" }]
            }),
            json!({
                "slot": "InnerTop",
                "transferable_type": "AdditionalClothingSkinAlphaMask",
                "transferable_id": "t-mask.transferable",
                "image_id": "img-mask",
                "layers": [{ "node_id": "node-mask" }]
            }),
            json!({
                "slot": "Iris",
                "transferable_type": "IrisPosition",
                "transferable_id": "t-iris.transferable",
                "image_id": "img-iris",
                "layers": [{ "node_id": "node-iris" }]
            }),
        ];

        let inner = select_single_texture_by_slot(&textures, "InnerTop", false).unwrap();
        assert_eq!(inner.transferable_id, "t-inner.transferable");
        assert_eq!(inner.default_node_id.as_deref(), Some("node-inner"));

        let iris = select_single_texture_by_slot(&textures, "Iris", false).unwrap();
        assert_eq!(iris.image_id, "img-iris");

        let err = select_single_texture_by_slot(&textures, "EyeIris", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("UNKNOWN_TEXTURE_SLOT"));
        assert!(err.contains("Iris"));
    }

    #[test]
    fn expand_texture_steps_supports_transparent_and_custom_imports() {
        // Mixed array
        let ops = expand_texture_steps(json!([
            { "slot": "InnerTop", "transparent": true, "verify": true },
            { "slot": "Iris", "path": "custom/iris.png" }
        ]))
        .unwrap();
        assert_eq!(ops.len(), 2);
        assert!(matches!(ops[0], TextureSpecOp::Transparent(_)));
        assert!(matches!(ops[1], TextureSpecOp::Import(_)));

        // Slot map
        let map_ops = expand_texture_steps(json!({
            "InnerBottom": "transparent",
            "Eyeline": "custom/eyeline.png"
        }))
        .unwrap();
        assert_eq!(map_ops.len(), 2);

        // Legacy string array
        let legacy = expand_texture_steps(json!(["InnerTop", "InnerBottom"])).unwrap();
        assert_eq!(legacy.len(), 1);
        assert!(matches!(legacy[0], TextureSpecOp::Transparent(_)));
    }
}
