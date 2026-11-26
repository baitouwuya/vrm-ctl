use super::audit::audit_character;
use super::textures::{
    expand_texture_steps, import_texture_slot, make_transparent_texture, TextureSpecOp,
};
use super::attach_expected_model;
use crate::client::BridgeClient;
use crate::review::{build_review_sheet, review_to_json, CaptureRenderOpts};
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::path::Path;

#[derive(Debug, Deserialize)]
pub(crate) struct CharacterSpec {
    #[serde(default)]
    source: Option<Value>,
    #[serde(default)]
    pub(crate) presets: Vec<PresetStep>,
    #[serde(default)]
    params: Option<Value>,
    #[serde(default)]
    pub(crate) allow_overdrive: bool,
    #[serde(default)]
    pub(crate) height_cm: Option<f64>,
    #[serde(default)]
    tolerance_cm: Option<f64>,
    #[serde(default)]
    colors: Option<Value>,
    #[serde(default)]
    ignore_unavailable_colors: bool,
    #[serde(default)]
    textures: Option<Value>,
    #[serde(default)]
    save_vroid: Option<Value>,
    #[serde(default)]
    review: Option<Value>,
    #[serde(default)]
    export_vrm: Option<Value>,
    #[serde(default)]
    audit: Option<Value>,
    #[serde(default)]
    quit_after: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PresetStep {
    action: String,
    #[serde(flatten)]
    params: Map<String, Value>,
}


pub fn apply_spec(client: &mut BridgeClient, raw: Value) -> Result<Value> {
    let spec: CharacterSpec = serde_json::from_value(raw).context("Invalid character spec JSON")?;
    validate_spec(&spec)?;
    apply_spec_inner(client, spec)
}

pub(crate) fn validate_spec(spec: &CharacterSpec) -> Result<()> {
    if spec.height_cm.is_none()
        && spec.params.is_none()
        && spec.colors.is_none()
        && spec.textures.is_none()
        && spec.save_vroid.is_none()
        && spec.review.is_none()
        && spec.export_vrm.is_none()
        && spec.audit.is_none()
        && spec.presets.is_empty()
        && spec.source.is_none()
    {
        bail!("Character spec has no source or workflow steps");
    }
    for preset in &spec.presets {
        if !matches!(
            preset.action.to_ascii_lowercase().as_str(),
            "apply" | "apply_preset" | "clear_preset" | "transparent_texture"
        ) {
            bail!(
                "Unknown preset action '{}'; expected apply (or apply_preset), clear_preset, or transparent_texture",
                preset.action
            );
        }
    }
    Ok(())
}

const KNOWN_PARAM_DOMAINS: &[&str] = &["body", "face", "clothing", "general", "expressions"];

fn infer_param_domain_from_id(id: &str) -> Option<&'static str> {
    let prefix = id.split('/').next()?.trim();
    KNOWN_PARAM_DOMAINS
        .iter()
        .copied()
        .find(|d| d.eq_ignore_ascii_case(prefix))
}

pub(crate) fn expand_param_batches(raw_params: Value, default_overdrive: bool) -> Result<Vec<Value>> {
    // Form 1: Array of domain blocks `[{ "domain": "body", "changes": [...] }, ...]`
    // OR legacy array of change objects `[{ "id": "body/WholeBody/003", "value": 0.2 }, ...]`
    if let Some(arr) = raw_params.as_array() {
        if arr.is_empty() {
            return Ok(Vec::new());
        }
        let is_domain_blocks = arr
            .iter()
            .all(|item| item.is_object() && item.get("changes").is_some());
        if is_domain_blocks {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let mut obj = item.clone();
                if obj.get("domain").is_none() {
                    obj["domain"] = json!("face");
                }
                if obj.get("allow_overdrive").is_none() {
                    obj["allow_overdrive"] = json!(default_overdrive);
                }
                out.push(obj);
            }
            return Ok(out);
        }
        // Group bare change items by ID domain prefix (defaulting unprefixed IDs to "face")
        let mut grouped: Vec<(String, Vec<Value>)> = Vec::new();
        for item in arr {
            let domain = item
                .get("id")
                .and_then(Value::as_str)
                .and_then(infer_param_domain_from_id)
                .unwrap_or("face");
            if let Some((_, list)) = grouped.iter_mut().find(|(d, _)| d == domain) {
                list.push(item.clone());
            } else {
                grouped.push((domain.to_string(), vec![item.clone()]));
            }
        }
        return Ok(grouped
            .into_iter()
            .map(|(domain, changes)| {
                json!({
                    "domain": domain,
                    "allow_overdrive": default_overdrive,
                    "changes": changes,
                })
            })
            .collect());
    }

    if let Some(map) = raw_params.as_object() {
        // Form 2: Single domain object `{ "domain": "body", "changes": ... }`
        if map.contains_key("changes") {
            let mut obj = raw_params;
            if obj.get("domain").is_none() {
                obj["domain"] = json!("face");
            }
            if obj.get("allow_overdrive").is_none() {
                obj["allow_overdrive"] = json!(default_overdrive);
            }
            return Ok(vec![obj]);
        }

        // Form 3: Domain-keyed object `{ "body": [...], "face": {...} }`
        let all_domain_keys = !map.is_empty()
            && map.keys().all(|k| {
                KNOWN_PARAM_DOMAINS
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(k))
            });
        if all_domain_keys {
            let mut out = Vec::new();
            for &canonical in KNOWN_PARAM_DOMAINS {
                for (k, v) in map {
                    if !k.eq_ignore_ascii_case(canonical) {
                        continue;
                    }
                    if let Some(sub_obj) = v.as_object() {
                        if sub_obj.contains_key("changes") {
                            let mut batch = v.clone();
                            batch["domain"] = json!(canonical);
                            if batch.get("allow_overdrive").is_none() {
                                batch["allow_overdrive"] = json!(default_overdrive);
                            }
                            out.push(batch);
                            continue;
                        }
                    }
                    out.push(json!({
                        "domain": canonical,
                        "allow_overdrive": default_overdrive,
                        "changes": v,
                    }));
                }
            }
            return Ok(out);
        }

        // Form 4: Bare `{ "id": value, ... }` map (auto-grouped by known domain prefix)
        let mut grouped: Vec<(String, Map<String, Value>)> = Vec::new();
        for (k, v) in map {
            let domain = infer_param_domain_from_id(k).unwrap_or("face");
            if let Some((_, sub)) = grouped.iter_mut().find(|(d, _)| d == domain) {
                sub.insert(k.clone(), v.clone());
            } else {
                let mut sub = Map::new();
                sub.insert(k.clone(), v.clone());
                grouped.push((domain.to_string(), sub));
            }
        }
        return Ok(grouped
            .into_iter()
            .map(|(domain, changes)| {
                json!({
                    "domain": domain,
                    "allow_overdrive": default_overdrive,
                    "changes": Value::Object(changes),
                })
            })
            .collect());
    }

    bail!("spec.params must be an object or array of parameter batches");
}

fn apply_spec_inner(client: &mut BridgeClient, spec: CharacterSpec) -> Result<Value> {
    let mut trace = Vec::new();
    let source_result = apply_source(client, spec.source.as_ref())?;
    let model_token = source_result
        .get("model_token")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Source did not produce a model_token"))?
        .to_string();
    trace.push(json!({ "step": "source", "result": source_result }));

    for (index, preset) in spec.presets.iter().enumerate() {
        let action = preset.action.to_ascii_lowercase();
        let mut params = Value::Object(preset.params.clone());
        match action.as_str() {
            "apply" | "apply_preset" | "clear_preset" => {
                params = attach_expected_model(params, Some(&model_token));
                let result = client.call("apply_preset", params)?;
                trace.push(json!({ "step": format!("preset[{index}]"), "action": action, "result": result }));
            }
            "transparent_texture" => {
                params = attach_expected_model(params, Some(&model_token));
                let result = make_transparent_texture(client, params)?;
                trace.push(json!({ "step": format!("preset[{index}]"), "action": action, "result": result }));
            }
            _ => unreachable!("validate_spec checks preset actions"),
        }
    }

    if let Some(raw_params) = spec.params {
        let batches = expand_param_batches(raw_params, spec.allow_overdrive)?;
        let multi = batches.len() > 1;
        for (idx, batch) in batches.into_iter().enumerate() {
            let result = client.call(
                "set_params",
                attach_expected_model(batch, Some(&model_token)),
            )?;
            let step = if multi {
                format!("params[{idx}]")
            } else {
                "params".to_string()
            };
            trace.push(json!({ "step": step, "result": result }));
        }
    }

    if let Some(raw_colors) = spec.colors {
        let mut params = if raw_colors.get("changes").is_some() {
            raw_colors
        } else {
            json!({ "changes": raw_colors })
        };
        if spec.ignore_unavailable_colors && params.get("ignore_unavailable").is_none() {
            params["ignore_unavailable"] = json!(true);
        }
        let result = client.call(
            "set_colors",
            attach_expected_model(params, Some(&model_token)),
        )?;
        trace.push(json!({ "step": "colors", "result": result }));
    }

    if let Some(raw_textures) = spec.textures {
        let ops = expand_texture_steps(raw_textures)?;
        let multi = ops.len() > 1;
        for (idx, op) in ops.into_iter().enumerate() {
            let result = match op {
                TextureSpecOp::Transparent(params) => make_transparent_texture(
                    client,
                    attach_expected_model(params, Some(&model_token)),
                )?,
                TextureSpecOp::Import(params) => import_texture_slot(
                    client,
                    attach_expected_model(params, Some(&model_token)),
                )?,
            };
            let step = if multi {
                format!("textures[{idx}]")
            } else {
                "textures".to_string()
            };
            trace.push(json!({ "step": step, "result": result }));
        }
    }

    if let Some(target_cm) = spec.height_cm {
        let mut params = json!({ "cm": target_cm });
        if let Some(tolerance) = spec.tolerance_cm {
            params["tolerance_cm"] = json!(tolerance);
        }
        let result = client.call(
            "set_height",
            attach_expected_model(params, Some(&model_token)),
        )?;
        trace.push(json!({ "step": "height", "result": result }));
    }

    if let Some(raw_save) = spec.save_vroid {
        let mut params = if raw_save.is_string() {
            json!({ "path": raw_save })
        } else {
            raw_save
        };
        if params.get("track_recent").is_none() {
            params["track_recent"] = json!(false);
        }
        let result = client.call(
            "save_vroid",
            attach_expected_model(params, Some(&model_token)),
        )?;
        trace.push(json!({ "step": "save_vroid", "result": result }));
    }

    if let Some(raw_review) = spec.review {
        let result = run_review(client, raw_review)?;
        trace.push(json!({ "step": "review", "result": result }));
    }

    let mut artifacts = Map::new();
    let exported_vrm_path = if let Some(raw_export) = spec.export_vrm {
        let params = if raw_export.is_string() {
            json!({ "path": raw_export })
        } else {
            raw_export
        };
        let result = client.call(
            "export_vrm",
            attach_expected_model(params, Some(&model_token)),
        )?;
        let path = result
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string);
        artifacts.insert("export_vrm".into(), result.clone());
        trace.push(json!({ "step": "export_vrm", "result": result }));
        path
    } else {
        None
    };

    let audit = if let Some(mut raw_audit) = spec.audit {
        if let Some(path) = exported_vrm_path {
            if let Some(obj) = raw_audit.as_object_mut() {
                obj.insert("vrm_path".into(), json!(path));
            }
        }
        let result = audit_character(client, attach_expected_model(raw_audit, Some(&model_token)))?;
        if !result
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            bail!(
                "Character audit assertions failed: {}",
                result.get("failures").unwrap_or(&Value::Null)
            );
        }
        trace.push(json!({ "step": "audit", "result": result }));
        Some(result)
    } else {
        None
    };

    let quit_result = if let Some(ref raw_quit) = spec.quit_after {
        match raw_quit {
            Value::Bool(false) | Value::Null => None,
            Value::Bool(true) => {
                let qr = client.quit_with_fallback(true)?;
                trace.push(json!({ "step": "quit_after", "result": qr }));
                Some(qr)
            }
            Value::Object(map) => {
                let discard = map.get("discard").and_then(Value::as_bool).unwrap_or(true);
                let qr = if let Some(ms) = map.get("grace_ms").and_then(Value::as_u64) {
                    client.quit_with_fallback_grace(
                        discard,
                        std::time::Duration::from_millis(ms.clamp(200, 30_000)),
                    )?
                } else {
                    client.quit_with_fallback(discard)?
                };
                trace.push(json!({ "step": "quit_after", "result": qr }));
                Some(qr)
            }
            _ => bail!("spec.quit_after must be a boolean or an object {{discard, grace_ms}}"),
        }
    } else {
        None
    };

    let mut out = json!({
        "ok": true,
        "model_token": model_token,
        "trace": trace,
        "audit": audit,
        "artifacts": artifacts,
    });
    if let Some(qr) = quit_result {
        out["quit"] = qr;
    }
    Ok(out)
}


fn apply_source(client: &mut BridgeClient, source: Option<&Value>) -> Result<Value> {
    if let Some(source) = source {
        match source {
            Value::String(kind) if kind.eq_ignore_ascii_case("current") => {}
            Value::String(variant) => {
                client.call(
                    "create_avatar",
                    json!({ "variant": variant, "force": true }),
                )?;
            }
            Value::Object(map) => {
                if let Some(variant) = map
                    .get("create")
                    .or_else(|| map.get("create_variant"))
                    .and_then(Value::as_str)
                {
                    client.call(
                        "create_avatar",
                        json!({
                            "variant": variant,
                            "force": map.get("force").and_then(Value::as_bool).unwrap_or(true),
                        }),
                    )?;
                } else if let Some(path) = map
                    .get("open")
                    .or_else(|| map.get("open_path"))
                    .or_else(|| map.get("path"))
                    .and_then(Value::as_str)
                {
                    client.call(
                        "open_vroid",
                        json!({
                            "path": path,
                            "force": map.get("force").and_then(Value::as_bool).unwrap_or(true),
                            "track_recent": map.get("track_recent"),
                        }),
                    )?;
                } else if map.get("current").and_then(Value::as_bool) != Some(true) {
                    bail!(
                        "source object must contain create, open, open_path, path, or current=true"
                    );
                }
            }
            _ => bail!("source must be 'current', a create variant, or an object"),
        }
    }
    client.call("status", json!({}))
}

fn run_review(client: &mut BridgeClient, args: Value) -> Result<Value> {
    let views = args
        .get("views")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| {
            vec![
                "front".to_string(),
                "three_quarter".to_string(),
                "side".to_string(),
                "full_front".to_string(),
            ]
        });
    let tile_size = args.get("tile_size").and_then(Value::as_u64).unwrap_or(512) as u32;
    let out_path = args
        .get("path")
        .or_else(|| args.get("out"))
        .and_then(Value::as_str)
        .map(Path::new);
    let opts = CaptureRenderOpts {
        ortho: args.get("ortho").and_then(Value::as_bool).unwrap_or(false),
        fov: args.get("fov").and_then(Value::as_f64).map(|v| v as f32),
        zoom: args.get("zoom").and_then(Value::as_f64).map(|v| v as f32),
        y_offset: args
            .get("y_offset")
            .and_then(Value::as_f64)
            .map(|v| v as f32),
        transparent: args
            .get("transparent")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let sheet = build_review_sheet(client, &views, tile_size, &opts, out_path)?;
    Ok(review_to_json(&sheet, out_path, false))
}

