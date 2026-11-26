use super::textures::{inspect_png_file, texture_matches_category};
use super::vrm_glb::parse_vrm_glb;
use super::{attach_expected_model, TempFiles};
use crate::client::BridgeClient;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

pub fn audit_character(client: &mut BridgeClient, args: Value) -> Result<Value> {
    let expected_model = args.get("expected_model").and_then(Value::as_str);
    let status = client.call("status", json!({}))?;
    let model_token = status
        .get("model_token")
        .and_then(Value::as_str)
        .or(expected_model)
        .map(str::to_string);
    let height = client.call("get_height", json!({}))?;
    let parts = client.call("list_parts", json!({}))?;
    let colors = client.call(
        "list_colors",
        attach_expected_model(json!({ "available_only": false }), model_token.as_deref()),
    )?;
    let unlock = args.get("unlock").and_then(Value::as_bool).unwrap_or(false);
    let include_skin_masks = args
        .get("include_skin_masks")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let textures = client.call(
        "list_textures",
        attach_expected_model(
            json!({ "unlock": unlock, "per_hair_category": true }),
            model_token.as_deref(),
        ),
    )?;

    let requested_categories = args
        .get("categories")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|items| !items.is_empty())
        .unwrap_or_else(|| {
            vec![
                "InnerTop".to_string(),
                "InnerBottom".to_string(),
                "Body".to_string(),
            ]
        });

    let mut temp = TempFiles::new();
    let mut texture_reports = Vec::new();
    for category in &requested_categories {
        let mut matched = false;
        for texture in textures
            .get("textures")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut one = HashSet::new();
            one.insert(category.to_ascii_lowercase());
            if !texture_matches_category(texture, &one, include_skin_masks) {
                continue;
            }
            let transferable_id = texture.get("transferable_id").and_then(Value::as_str);
            let image_id = texture.get("image_id").and_then(Value::as_str);
            let Some((transferable_id, image_id)) = transferable_id.zip(image_id) else {
                continue;
            };
            for layer in texture
                .get("layers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(node_id) = layer.get("node_id").and_then(Value::as_str) else {
                    continue;
                };
                matched = true;
                let path = temp.path("png");
                let mut request = json!({
                    "transferable_id": transferable_id,
                    "image_id": image_id,
                    "node_id": node_id,
                    "path": path.to_string_lossy(),
                });
                request = attach_expected_model(request, model_token.as_deref());
                let exported = client.call("export_texture", request)?;
                let metrics = inspect_png_file(&path)?;
                texture_reports.push(json!({
                    "category": category,
                    "slot": texture.get("slot"),
                    "transferable_type": texture.get("transferable_type"),
                    "transferable_id": transferable_id,
                    "image_id": image_id,
                    "node_id": node_id,
                    "export": exported,
                    "metrics": metrics.to_value(),
                }));
            }
        }
        if !matched {
            texture_reports.push(json!({
                "category": category,
                "matched": false,
                "metrics": Value::Null,
            }));
        }
    }

    let skin_color = colors
        .get("colors")
        .and_then(Value::as_array)
        .and_then(|items| {
            let match_skin = |item: &&Value, require_main: bool| {
                let hay = format!(
                    "{} {} {}",
                    item.get("id").and_then(Value::as_str).unwrap_or(""),
                    item.get("category").and_then(Value::as_str).unwrap_or(""),
                    item.get("label").and_then(Value::as_str).unwrap_or("")
                )
                .to_ascii_lowercase();
                if require_main {
                    hay.contains("skin") && hay.contains("maincolor")
                } else {
                    hay.contains("skin")
                }
            };
            items
                .iter()
                .find(|item| match_skin(item, true))
                .or_else(|| items.iter().find(|item| match_skin(item, false)))
        })
        .cloned()
        .unwrap_or(Value::Null);

    let mut token_failures = Vec::new();
    for (name, response) in [
        ("height", &height),
        ("parts", &parts),
        ("colors", &colors),
        ("textures", &textures),
    ] {
        if let (Some(expected), Some(observed)) = (
            model_token.as_deref(),
            response.get("model_token").and_then(Value::as_str),
        ) {
            if expected != observed {
                token_failures.push(json!(format!(
                    "model changed during audit: {name} returned token {observed}, expected {expected}"
                )));
            }
        }
    }
    let mut audit = json!({
        "passed": token_failures.is_empty(),
        "failures": token_failures,
        "model_token": model_token,
        "status": {
            "model_token": status.get("model_token"),
            "model_name": status.get("current_file"),
            "dirty": status.get("is_unsaved").and_then(Value::as_bool).unwrap_or(false),
            "model_open": status.get("model_open"),
        },
        "height": height,
        "parts": parts,
        "skin_color": skin_color,
        "textures": texture_reports,
        "pose_contract": {
            "viewport_pose": "A-pose",
            "vrm_export_rest_pose": "T-pose",
        },
    });

    let vrm_path = args.get("vrm_path").and_then(Value::as_str);
    if let Some(path) = vrm_path {
        audit["vrm"] = parse_vrm_glb(Path::new(path))?;
    }
    apply_audit_assertions(&mut audit, &args)?;
    Ok(audit)
}

pub(crate) fn apply_audit_assertions(audit: &mut Value, args: &Value) -> Result<()> {
    let mut failures = audit
        .get("failures")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let texture_reports = audit
        .get("textures")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let has_vrm = audit.get("vrm").is_some();
    let check_categories = |key: &str, want_transparent: bool, failures: &mut Vec<Value>| {
        if let Some(categories) = args.get(key).and_then(Value::as_array) {
            for category in categories.iter().filter_map(Value::as_str) {
                let matching: Vec<&Value> = texture_reports
                    .iter()
                    .filter(|item| item.get("category").and_then(Value::as_str) == Some(category))
                    .collect();
                let unmatched = matching.is_empty()
                    || matching
                        .iter()
                        .all(|item| item.get("matched").and_then(Value::as_bool) == Some(false));
                if unmatched
                    || matching.iter().any(|item| {
                        item.get("metrics")
                            .and_then(|metrics| {
                                if want_transparent {
                                    metrics.get("is_fully_transparent")
                                } else {
                                    metrics.get("is_fully_opaque")
                                }
                            })
                            .and_then(Value::as_bool)
                            != Some(true)
                    })
                {
                    let hint = if !want_transparent && unmatched && has_vrm {
                        " (Tip: for exported VRM embedded materials such as Body skin, use assert_vrm_opaque.)"
                    } else {
                        ""
                    };
                    failures.push(json!(if want_transparent {
                        format!("texture category '{category}' is not fully transparent")
                    } else {
                        format!("texture category '{category}' is not fully opaque{hint}")
                    }));
                }
            }
        }
    };
    check_categories("assert_transparent", true, &mut failures);
    check_categories("assert_opaque", false, &mut failures);

    if let Some(patterns) = args.get("assert_vrm_opaque").and_then(Value::as_array) {
        let vrm_materials = audit
            .get("vrm")
            .and_then(|v| v.get("materials"))
            .and_then(Value::as_array);
        for pattern in patterns.iter().filter_map(Value::as_str) {
            let pat = pattern.trim();
            if pat.is_empty() {
                continue;
            }
            let Some(materials) = vrm_materials else {
                failures.push(json!(format!(
                    "assert_vrm_opaque '{pat}' requires vrm_path to be provided"
                )));
                continue;
            };
            let pat_lower = pat.to_ascii_lowercase();
            let matched: Vec<&Value> = materials
                .iter()
                .filter(|mat| {
                    mat.get("name")
                        .and_then(Value::as_str)
                        .map(|n| n.to_ascii_lowercase().contains(&pat_lower))
                        .unwrap_or(false)
                })
                .collect();
            if matched.is_empty() {
                failures.push(json!(format!(
                    "VRM material opacity check failed: no VRM material name matched '{pat}'"
                )));
                continue;
            }
            for mat in matched {
                let mname = mat
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("<unnamed>");
                let fully_opaque = mat
                    .get("metrics")
                    .and_then(|m| m.get("is_fully_opaque"))
                    .and_then(Value::as_bool)
                    == Some(true);
                if !fully_opaque {
                    let amin = mat
                        .get("metrics")
                        .and_then(|m| m.get("alpha_min"))
                        .and_then(Value::as_u64);
                    let amax = mat
                        .get("metrics")
                        .and_then(|m| m.get("alpha_max"))
                        .and_then(Value::as_u64);
                    failures.push(json!(format!(
                        "VRM material '{mname}' (matched '{pat}') is not fully opaque (alpha_min={amin:?}, alpha_max={amax:?})"
                    )));
                }
            }
        }
    }

    if let Some(expected) = args.get("expected_skin_hex").and_then(Value::as_str) {
        let actual = audit
            .get("skin_color")
            .and_then(|v| v.get("hex"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let tolerance = args
            .get("skin_channel_tolerance")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u8;
        let expected_rgba = vrm_protocol::parse_rgba_color(&Value::String(expected.into()))
            .map_err(|e| anyhow!("expected_skin_hex: {e}"))?;
        let actual_rgba = audit
            .get("skin_color")
            .and_then(|v| v.get("rgba"))
            .and_then(Value::as_array)
            .map(|items| {
                [
                    items.first().and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    items.get(1).and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    items.get(2).and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    items.get(3).and_then(Value::as_f64).unwrap_or(1.0) as f32,
                ]
            });
        let matches = actual_rgba.map(|actual| {
            (0..3)
                .all(|i| ((actual[i] - expected_rgba[i]).abs() * 255.0).round() as u8 <= tolerance)
        }) == Some(true);
        if !matches {
            failures.push(json!(format!(
                "skin color mismatch: expected {expected}, actual {actual}"
            )));
        }
    }

    if let Some(expected) = args.get("expected_height_cm").and_then(Value::as_f64) {
        let tolerance = args
            .get("height_tolerance_cm")
            .or_else(|| args.get("tolerance_cm"))
            .and_then(Value::as_f64)
            .unwrap_or(0.08);
        let actual = audit
            .get("height")
            .and_then(|v| v.get("height_cm"))
            .and_then(Value::as_f64);
        if actual.map(|value| (value - expected).abs() <= tolerance) != Some(true) {
            failures.push(json!(format!(
                "height mismatch: expected {expected:.3}cm ± {tolerance:.3}cm, actual {actual:?}"
            )));
        }
    }

    if args
        .get("assert_vrm_t_pose")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        if audit
            .get("vrm")
            .and_then(|v| v.get("t_pose"))
            .and_then(|v| v.get("horizontal_alignment"))
            .and_then(Value::as_bool)
            != Some(true)
        {
            failures.push(json!("VRM rest-pose T-pose sanity check failed"));
        }
    }

    audit["passed"] = json!(failures.is_empty());
    audit["failures"] = Value::Array(failures);
    Ok(())
}

