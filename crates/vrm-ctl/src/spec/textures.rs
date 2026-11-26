use super::{attach_expected_model, TempFiles};
use crate::client::BridgeClient;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::Cursor;
use std::path::Path;

pub fn make_transparent_texture(client: &mut BridgeClient, args: Value) -> Result<Value> {
    let categories = args
        .get("categories")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("'categories' must be a non-empty array of texture slots"))?;
    let categories: Vec<String> = categories
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string())
                .ok_or_else(|| anyhow!("texture categories must contain non-empty strings"))
        })
        .collect::<Result<_>>()?;
    if categories.is_empty() {
        bail!("'categories' must contain at least one texture slot");
    }

    let expected_model = args.get("expected_model").and_then(Value::as_str);
    let unlock = args.get("unlock").and_then(Value::as_bool).unwrap_or(true);
    let verify = args.get("verify").and_then(Value::as_bool).unwrap_or(true);
    let include_skin_masks = args
        .get("include_skin_masks")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut list_params = json!({
        "unlock": unlock,
        "per_hair_category": true,
    });
    if let Some(token) = expected_model {
        list_params["expected_model"] = json!(token);
    }
    let listed = client.call("list_textures", list_params)?;
    let textures = listed
        .get("textures")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("list_textures returned no 'textures' array"))?;

    let wanted: HashSet<String> = categories.iter().map(|s| s.to_ascii_lowercase()).collect();
    let mut targets = Vec::new();
    let mut matched_categories = HashSet::new();
    let mut skipped_skin_masks = 0usize;
    for texture in textures {
        if !texture_matches_category(texture, &wanted, include_skin_masks) {
            if !include_skin_masks
                && is_skin_alpha_mask(texture)
                && texture_matches_category(texture, &wanted, true)
            {
                skipped_skin_masks += 1;
            }
            continue;
        }
        let transferable_id = texture
            .get("transferable_id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("list_textures entry is missing 'transferable_id'"))?;
        let image_id = texture
            .get("image_id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("list_textures entry is missing 'image_id'"))?;
        let layers = texture
            .get("layers")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("list_textures entry is missing 'layers'"))?;
        for layer in layers {
            let node_id = layer
                .get("node_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("editable texture layer is missing 'node_id'"))?;
            if let Some(slot_name) = texture.get("slot").and_then(Value::as_str) {
                matched_categories.insert(slot_name.to_ascii_lowercase());
            }
            for field in ["transferable_type", "transferable_id"] {
                if let Some(name) = texture.get(field).and_then(Value::as_str) {
                    matched_categories.insert(name.to_ascii_lowercase());
                }
            }
            if let Some(used_by) = texture.get("used_by_categories").and_then(Value::as_array) {
                for category in used_by.iter().filter_map(Value::as_str) {
                    matched_categories.insert(category.to_ascii_lowercase());
                }
            }
            targets.push((
                transferable_id.to_string(),
                image_id.to_string(),
                node_id.to_string(),
                texture.get("slot").cloned().unwrap_or(Value::Null),
                texture.get("transferable_type").cloned().unwrap_or(Value::Null),
            ));
        }
    }
    if targets.is_empty() {
        bail!(
            "No editable raster layers matched requested texture categories: {}",
            categories.join(", ")
        );
    }
    let missing: Vec<&str> = categories
        .iter()
        .filter(|category| !matched_categories.contains(&category.to_ascii_lowercase()))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        bail!(
            "No editable raster layers matched requested texture categories: {}",
            missing.join(", ")
        );
    }

    let mut temp = TempFiles::new();
    let mut changed = Vec::new();
    let mut seen = HashSet::new();
    for (transferable_id, image_id, node_id, slot, transferable_type) in targets {
        if !seen.insert((transferable_id.clone(), image_id.clone(), node_id.clone())) {
            continue;
        }
        let source_path = temp.path("png");
        let mut export_params = json!({
            "transferable_id": transferable_id,
            "image_id": image_id,
            "node_id": node_id,
            "path": source_path.to_string_lossy(),
        });
        export_params = attach_expected_model(export_params, expected_model);
        let exported = client.call("export_texture", export_params)?;
        let width = exported
            .get("width")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("export_texture did not return a positive width"))?
            as u32;
        let height = exported
            .get("height")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("export_texture did not return a positive height"))?
            as u32;
        if width == 0 || height == 0 {
            bail!("export_texture returned invalid dimensions {width}x{height}");
        }

        let transparent_path = temp.path("png");
        write_rgba_png(
            &transparent_path,
            width,
            height,
            &vec![0; width as usize * height as usize * 4],
        )?;
        let mut import_params = json!({
            "transferable_id": exported.get("transferable_id").and_then(Value::as_str).unwrap_or(""),
            "image_id": exported.get("image_id").and_then(Value::as_str).unwrap_or(""),
            "node_id": exported.get("node_id").and_then(Value::as_str).unwrap_or(""),
            "path": transparent_path.to_string_lossy(),
        });
        import_params = attach_expected_model(import_params, expected_model);
        client.call("import_texture", import_params)?;

        let mut verified = None;
        if verify {
            let verify_path = temp.path("png");
            let mut verify_params = json!({
                "transferable_id": exported.get("transferable_id").and_then(Value::as_str).unwrap_or(""),
                "image_id": exported.get("image_id").and_then(Value::as_str).unwrap_or(""),
                "node_id": exported.get("node_id").and_then(Value::as_str).unwrap_or(""),
                "path": verify_path.to_string_lossy(),
            });
            verify_params = attach_expected_model(verify_params, expected_model);
            client.call("export_texture", verify_params)?;
            let metrics = inspect_png_file(&verify_path)?;
            if metrics.alpha_min != 0 || metrics.alpha_max != 0 {
                bail!(
                    "Transparent texture verification failed for {}/{}/{}: alpha range {}..{}",
                    exported["transferable_id"],
                    exported["image_id"],
                    exported["node_id"],
                    metrics.alpha_min,
                    metrics.alpha_max
                );
            }
            verified = Some(metrics);
        }
        changed.push(json!({
            "slot": slot,
            "transferable_type": transferable_type,
            "transferable_id": exported.get("transferable_id"),
            "image_id": exported.get("image_id"),
            "node_id": exported.get("node_id"),
            "width": width,
            "height": height,
            "verified": verified.is_some(),
        }));
    }

    let changed_count = changed.len();
    Ok(json!({
        "ok": true,
        "categories": categories,
        "changed": changed,
        "count": changed_count,
        "skipped_skin_masks": skipped_skin_masks,
        "model_token": listed.get("model_token"),
    }))
}

fn is_skin_alpha_mask(texture: &Value) -> bool {
    texture
        .get("transferable_type")
        .and_then(Value::as_str)
        .map(|s| s.eq_ignore_ascii_case("AdditionalClothingSkinAlphaMask"))
        .unwrap_or(false)
}

pub(crate) fn texture_matches_category(
    texture: &Value,
    wanted: &HashSet<String>,
    include_skin_masks: bool,
) -> bool {
    let matches = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(|s| wanted.contains(&s.to_ascii_lowercase()))
            .unwrap_or(false)
    };
    if is_skin_alpha_mask(texture) && !include_skin_masks {
        // Never wipe or audit shared clothing skin-alpha masks when targeting a clothing slot
        // by slot name (e.g. "InnerTop"), unless the caller explicitly targets the mask type
        // or its exact transferable_id (or sets include_skin_masks=true).
        return matches(texture.get("transferable_type"))
            || matches(texture.get("transferable_id"));
    }
    if matches(texture.get("slot")) {
        return true;
    }
    if matches(texture.get("transferable_type")) || matches(texture.get("transferable_id")) {
        return true;
    }
    texture
        .get("used_by_categories")
        .and_then(Value::as_array)
        .map(|items| items.iter().any(|item| matches(Some(item))))
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedTextureTarget {
    pub(crate) slot: Value,
    pub(crate) transferable_type: Value,
    pub(crate) transferable_id: String,
    pub(crate) image_id: String,
    pub(crate) default_node_id: Option<String>,
}

pub(crate) fn select_single_texture_by_slot(
    textures: &[Value],
    slot_query: &str,
    include_skin_masks: bool,
) -> Result<ResolvedTextureTarget> {
    let q = slot_query.trim();
    if q.is_empty() {
        bail!("'slot' must be a non-empty texture slot name or transferable_id");
    }
    let mut wanted = HashSet::new();
    wanted.insert(q.to_ascii_lowercase());

    let matched: Vec<&Value> = textures
        .iter()
        .filter(|t| texture_matches_category(t, &wanted, include_skin_masks))
        .collect();

    if matched.is_empty() {
        let mut avail: Vec<String> = textures
            .iter()
            .filter_map(|t| {
                let s = t.get("slot").and_then(Value::as_str)?;
                let tt = t.get("transferable_type").and_then(Value::as_str).unwrap_or("");
                if !include_skin_masks && is_skin_alpha_mask(t) {
                    return None;
                }
                if !tt.is_empty() && !tt.eq_ignore_ascii_case(s) {
                    Some(format!("{s} ({tt})"))
                } else {
                    Some(s.to_string())
                }
            })
            .collect();
        avail.sort();
        avail.dedup();
        let tip = if q.eq_ignore_ascii_case("eyeiris") {
            " Tip: VRoid's iris texture slot is named 'Iris'."
        } else if q.eq_ignore_ascii_case("faceeyeline") {
            " Tip: VRoid's eyeline texture slot is named 'Eyeline'."
        } else {
            ""
        };
        bail!(
            "UNKNOWN_TEXTURE_SLOT: no editable texture matched '{q}'. Available slots: [{}].{tip}",
            avail.join(", ")
        );
    }

    if matched.len() > 1 {
        let desc: Vec<String> = matched
            .iter()
            .map(|t| {
                format!(
                    "{}/{} (slot={}, type={})",
                    t.get("transferable_id").and_then(Value::as_str).unwrap_or("?"),
                    t.get("image_id").and_then(Value::as_str).unwrap_or("?"),
                    t.get("slot").and_then(Value::as_str).unwrap_or("?"),
                    t.get("transferable_type").and_then(Value::as_str).unwrap_or("?"),
                )
            })
            .collect();
        bail!(
            "AMBIGUOUS_TEXTURE_SLOT: '{q}' matched {} textures: {}; specify exact transferable_id/image_id",
            matched.len(),
            desc.join(", ")
        );
    }

    let tex = matched[0];
    let transferable_id = tex
        .get("transferable_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Matched texture entry for '{q}' is missing 'transferable_id'"))?
        .to_string();
    let image_id = tex
        .get("image_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Matched texture entry for '{q}' is missing 'image_id'"))?
        .to_string();
    let default_node_id = tex
        .get("layers")
        .and_then(Value::as_array)
        .and_then(|layers| layers.first())
        .and_then(|layer| layer.get("node_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Ok(ResolvedTextureTarget {
        slot: tex.get("slot").cloned().unwrap_or(Value::Null),
        transferable_type: tex.get("transferable_type").cloned().unwrap_or(Value::Null),
        transferable_id,
        image_id,
        default_node_id,
    })
}

pub fn export_texture_slot(client: &mut BridgeClient, args: Value) -> Result<Value> {
    let expected_model = args.get("expected_model").and_then(Value::as_str);
    let out_path = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("export_texture requires a non-empty 'path'"))?;

    let (tid, iid, nid, slot_meta, type_meta) = if let (Some(t), Some(i)) = (
        args.get("transferable_id").and_then(Value::as_str),
        args.get("image_id").and_then(Value::as_str),
    ) {
        (
            t.to_string(),
            i.to_string(),
            args.get("node_id").and_then(Value::as_str).map(str::to_string),
            args.get("slot").cloned().unwrap_or(Value::Null),
            Value::Null,
        )
    } else {
        let slot_q = args
            .get("slot")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                anyhow!("Provide either ('transferable_id', 'image_id') or 'slot' (e.g. 'Iris', 'Eyeline', 'InnerTop')")
            })?;
        let unlock = args.get("unlock").and_then(Value::as_bool).unwrap_or(false);
        let include_skin_masks = args
            .get("include_skin_masks")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let listed = client.call(
            "list_textures",
            attach_expected_model(
                json!({ "unlock": unlock, "per_hair_category": true }),
                expected_model,
            ),
        )?;
        let textures = listed
            .get("textures")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("list_textures returned no 'textures' array"))?;
        let target = select_single_texture_by_slot(textures, slot_q, include_skin_masks)?;
        let node = args
            .get("node_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(target.default_node_id);
        (
            target.transferable_id,
            target.image_id,
            node,
            target.slot,
            target.transferable_type,
        )
    };

    let mut res = client.call(
        "export_texture",
        attach_expected_model(
            json!({
                "transferable_id": tid,
                "image_id": iid,
                "node_id": nid,
                "path": out_path,
            }),
            expected_model,
        ),
    )?;
    if let Some(obj) = res.as_object_mut() {
        if !slot_meta.is_null() {
            obj.insert("slot".into(), slot_meta);
        }
        if !type_meta.is_null() {
            obj.insert("transferable_type".into(), type_meta);
        }
    }
    Ok(res)
}

pub fn import_texture_slot(client: &mut BridgeClient, args: Value) -> Result<Value> {
    let expected_model = args.get("expected_model").and_then(Value::as_str);
    let in_path = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("import_texture requires a non-empty 'path'"))?;
    if !Path::new(in_path).is_file() {
        bail!("Input texture PNG file does not exist: '{in_path}'");
    }
    let add_layer = args
        .get("add_layer")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (tid, iid, nid, slot_meta, type_meta) = if let (Some(t), Some(i)) = (
        args.get("transferable_id").and_then(Value::as_str),
        args.get("image_id").and_then(Value::as_str),
    ) {
        let node = if add_layer {
            None
        } else {
            args.get("node_id").and_then(Value::as_str).map(str::to_string)
        };
        (
            t.to_string(),
            i.to_string(),
            node,
            args.get("slot").cloned().unwrap_or(Value::Null),
            Value::Null,
        )
    } else {
        let slot_q = args
            .get("slot")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                anyhow!("Provide either ('transferable_id', 'image_id') or 'slot' (e.g. 'Iris', 'Eyeline', 'InnerTop')")
            })?;
        let unlock = args.get("unlock").and_then(Value::as_bool).unwrap_or(false);
        let include_skin_masks = args
            .get("include_skin_masks")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let listed = client.call(
            "list_textures",
            attach_expected_model(
                json!({ "unlock": unlock, "per_hair_category": true }),
                expected_model,
            ),
        )?;
        let textures = listed
            .get("textures")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("list_textures returned no 'textures' array"))?;
        let target = select_single_texture_by_slot(textures, slot_q, include_skin_masks)?;
        let node = if add_layer {
            None
        } else {
            args.get("node_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(target.default_node_id)
        };
        (
            target.transferable_id,
            target.image_id,
            node,
            target.slot,
            target.transferable_type,
        )
    };

    let mut res = client.call(
        "import_texture",
        attach_expected_model(
            json!({
                "transferable_id": tid,
                "image_id": iid,
                "node_id": nid,
                "path": in_path,
            }),
            expected_model,
        ),
    )?;
    if let Some(obj) = res.as_object_mut() {
        if !slot_meta.is_null() {
            obj.insert("slot".into(), slot_meta);
        }
        if !type_meta.is_null() {
            obj.insert("transferable_type".into(), type_meta);
        }
    }
    Ok(res)
}

#[derive(Debug, Clone)]
pub(crate) struct TextureMetrics {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) alpha_min: u8,
    pub(crate) alpha_max: u8,
    pub(crate) non_zero_alpha_ratio: f64,
    pub(crate) opaque_alpha_ratio: f64,
}

impl TextureMetrics {
    pub(crate) fn is_fully_transparent(&self) -> bool {
        self.alpha_min == 0 && self.alpha_max == 0
    }

    pub(crate) fn is_fully_opaque(&self) -> bool {
        self.alpha_min == 255 && self.alpha_max == 255
    }

    pub(crate) fn to_value(&self) -> Value {
        json!({
            "width": self.width,
            "height": self.height,
            "alpha_min": self.alpha_min,
            "alpha_max": self.alpha_max,
            "is_fully_transparent": self.is_fully_transparent(),
            "is_fully_opaque": self.is_fully_opaque(),
            "non_zero_alpha_ratio": self.non_zero_alpha_ratio,
            "opaque_alpha_ratio": self.opaque_alpha_ratio,
        })
    }
}

pub(crate) fn inspect_png_file(path: &Path) -> Result<TextureMetrics> {
    let bytes = fs::read(path)
        .with_context(|| format!("Failed to read exported PNG '{}'.", path.display()))?;
    inspect_png_bytes(&bytes)
}

pub(crate) fn inspect_png_bytes(bytes: &[u8]) -> Result<TextureMetrics> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer)?;
    let raw = &buffer[..info.buffer_size()];
    let mut alpha_min = 255;
    let mut alpha_max = 0;
    let mut non_zero = 0usize;
    let mut opaque = 0usize;
    let pixels = (info.width as usize) * (info.height as usize);
    match info.color_type {
        png::ColorType::Rgba => {
            for alpha in raw.chunks_exact(4).map(|px| px[3]) {
                alpha_min = alpha_min.min(alpha);
                alpha_max = alpha_max.max(alpha);
                non_zero += usize::from(alpha != 0);
                opaque += usize::from(alpha == 255);
            }
        }
        png::ColorType::Rgb => {
            alpha_min = 255;
            alpha_max = 255;
            non_zero = pixels;
            opaque = pixels;
        }
        png::ColorType::GrayscaleAlpha => {
            for alpha in raw.chunks_exact(2).map(|px| px[1]) {
                alpha_min = alpha_min.min(alpha);
                alpha_max = alpha_max.max(alpha);
                non_zero += usize::from(alpha != 0);
                opaque += usize::from(alpha == 255);
            }
        }
        png::ColorType::Grayscale => {
            alpha_min = 255;
            alpha_max = 255;
            non_zero = pixels;
            opaque = pixels;
        }
        png::ColorType::Indexed => {
            alpha_min = 255;
            alpha_max = 255;
            non_zero = pixels;
            opaque = pixels;
        }
    }
    Ok(TextureMetrics {
        width: info.width,
        height: info.height,
        alpha_min,
        alpha_max,
        non_zero_alpha_ratio: if pixels == 0 {
            0.0
        } else {
            non_zero as f64 / pixels as f64
        },
        opaque_alpha_ratio: if pixels == 0 {
            0.0
        } else {
            opaque as f64 / pixels as f64
        },
    })
}

pub(crate) fn write_rgba_png(path: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<()> {
    if pixels.len() != width as usize * height as usize * 4 {
        bail!("RGBA buffer size does not match {width}x{height}");
    }
    let file = fs::File::create(path)?;
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(pixels)?;
    Ok(())
}


#[derive(Debug)]
pub(crate) enum TextureSpecOp {
    Transparent(Value),
    Import(Value),
}

pub(crate) fn expand_texture_steps(raw: Value) -> Result<Vec<TextureSpecOp>> {
    // Form 1: Array of strings -> single make_transparent_texture batch
    // OR Array of texture step objects:
    //   { "slot": "Iris", "path": "custom.png", ... }
    //   { "slot": "InnerTop", "transparent": true, ... }
    //   { "categories": ["InnerTop", "InnerBottom"], "transparent": true, ... }
    if let Some(arr) = raw.as_array() {
        if arr.is_empty() {
            return Ok(Vec::new());
        }
        if arr.iter().all(Value::is_string) {
            return Ok(vec![TextureSpecOp::Transparent(json!({ "categories": arr }))]);
        }
        let mut ops = Vec::with_capacity(arr.len());
        for item in arr {
            if let Some(slot_str) = item.as_str() {
                ops.push(TextureSpecOp::Transparent(
                    json!({ "categories": [slot_str] }),
                ));
                continue;
            }
            let Some(obj) = item.as_object() else {
                bail!("spec.textures array items must be slot strings or objects");
            };
            if obj.get("path").and_then(Value::as_str).is_some() {
                ops.push(TextureSpecOp::Import(item.clone()));
            } else if obj.get("transparent").and_then(Value::as_bool) == Some(true)
                || obj.get("categories").is_some()
            {
                let mut params = item.clone();
                if params.get("categories").is_none() {
                    if let Some(slot) = obj.get("slot").and_then(Value::as_str) {
                        params["categories"] = json!([slot]);
                    } else {
                        bail!("transparent texture step requires 'categories' or 'slot'");
                    }
                }
                ops.push(TextureSpecOp::Transparent(params));
            } else {
                bail!("spec.textures object entry must specify 'path' (custom PNG import) or 'transparent: true' / 'categories'");
            }
        }
        return Ok(ops);
    }

    // Form 2: Object
    if let Some(map) = raw.as_object() {
        if map.contains_key("categories") {
            return Ok(vec![TextureSpecOp::Transparent(raw)]);
        }
        if map.contains_key("path") {
            return Ok(vec![TextureSpecOp::Import(raw)]);
        }
        // Form 3: Map of `{ "<slot>": "<png_path>" | "transparent" | { ... } }`
        let mut ops = Vec::new();
        for (slot, val) in map {
            match val {
                Value::String(s) if s.eq_ignore_ascii_case("transparent") => {
                    ops.push(TextureSpecOp::Transparent(json!({ "categories": [slot] })));
                }
                Value::String(path) => {
                    ops.push(TextureSpecOp::Import(json!({ "slot": slot, "path": path })));
                }
                Value::Object(sub) => {
                    let mut entry = val.clone();
                    if entry.get("slot").is_none() && entry.get("categories").is_none() {
                        entry["slot"] = json!(slot);
                    }
                    if sub.contains_key("path") {
                        ops.push(TextureSpecOp::Import(entry));
                    } else if sub.get("transparent").and_then(Value::as_bool) == Some(true)
                        || sub.contains_key("categories")
                    {
                        if entry.get("categories").is_none() {
                            entry["categories"] = json!([slot]);
                        }
                        ops.push(TextureSpecOp::Transparent(entry));
                    } else {
                        bail!("spec.textures['{slot}'] must specify 'path' or 'transparent: true'");
                    }
                }
                _ => bail!("spec.textures['{slot}'] must be a PNG file path, 'transparent', or an object"),
            }
        }
        return Ok(ops);
    }

    bail!("spec.textures must be an array or object");
}

