use crate::il2cpp::{Il2CppApi, Il2CppObject};
use crate::ops::state::{
    check_expected_token, ensure_edit_screen, resolve_live_model, selector_for_area,
    wait_until_settled, walk_categories, LiveModel,
};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr;
use std::time::Duration;

const ALLOWED_MORPH_VMS: &[&str] = &[
    "BlendShapeTransformParameterViewModel",
    "CombinedBlendShapeTransformParameterViewModel",
    "BoneTransformParameterViewModel",
    "CombinedBoneTransformParameterViewModel",
];

pub struct SliderEntry {
    pub vm: *mut Il2CppObject,
    pub id: String,
    pub key: Option<String>,
    pub label: String,
    pub en_label: Option<String>,
    pub category: String,
    pub category_key: String,
    pub vm_type: String,
    pub canonical: String,
    pub prop_setter: &'static str,
    pub prop_getter: &'static str,
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub editable: bool,
}

fn read_path_key_str(a: &Il2CppApi, obj: *mut Il2CppObject) -> Option<String> {
    read_path_key_str_inner(a, obj, 0)
}

fn read_path_key_str_inner(a: &Il2CppApi, obj: *mut Il2CppObject, depth: u8) -> Option<String> {
    if obj.is_null() || depth > 4 {
        return None;
    }
    if a.obj_full_name(obj) == "System.String" {
        return a.read_string(obj).filter(|s| !s.is_empty());
    }
    if a.has_method(obj, "get_Key", 0) {
        if let Ok(Some(k)) = a.get_string(obj, "Key") {
            if !k.is_empty() {
                return Some(k);
            }
        }
    }
    if let Ok(ks) = a.get_field_ptr(obj, "_key") {
        if let Some(k) = a.read_string(ks).filter(|s| !s.is_empty()) {
            return Some(k);
        }
    }
    // TemplateContentPathBase<T> (e.g. TemplateBlendShapeTransformPath) stores
    // `templatePath` + `editableElementPath` and does not override `ToString()`.
    let tpl = a
        .get_field_ptr(obj, "templatePath")
        .ok()
        .and_then(|p| read_path_key_str_inner(a, p, depth + 1));
    let elem = a
        .get_field_ptr(obj, "editableElementPath")
        .ok()
        .and_then(|p| read_path_key_str_inner(a, p, depth + 1));
    match (tpl, elem) {
        (Some(t), Some(e)) => return Some(format!("{t}/{e}")),
        (Some(t), None) => return Some(t),
        (None, Some(e)) => return Some(e),
        (None, None) => {}
    }
    a.get_string(obj, "ToString")
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
}

fn extract_param_key(a: &Il2CppApi, vm: *mut Il2CppObject) -> Option<String> {
    if a.has_method(vm, "get_CombinedValue", 0) {
        for (neg_f, pos_f) in [
            ("_pathNegative", "_pathPositive"),
            ("_negativeBlendShapePath", "_positiveBlendShapePath"),
            ("_boneElementKeyNegative", "_boneElementKeyPositive"),
        ] {
            let neg = a
                .get_field_ptr(vm, neg_f)
                .ok()
                .and_then(|o| read_path_key_str(a, o));
            let pos = a
                .get_field_ptr(vm, pos_f)
                .ok()
                .and_then(|o| read_path_key_str(a, o));
            let parts: Vec<String> = [neg, pos].into_iter().flatten().collect();
            if !parts.is_empty() {
                return Some(parts.join("|"));
            }
        }
    }
    for f in ["_path", "_boneElementKey"] {
        if let Ok(obj) = a.get_field_ptr(vm, f) {
            if let Some(k) = read_path_key_str(a, obj) {
                return Some(k);
            }
        }
    }
    if a.has_method(vm, "get_Path", 0) {
        if let Ok(obj) = a.get_obj(vm, "Path") {
            if let Some(k) = read_path_key_str(a, obj) {
                return Some(k);
            }
        }
    }
    None
}

fn canonical_key_of(a: &Il2CppApi, vm: *mut Il2CppObject) -> String {
    let cls = unsafe { (a.object_get_class)(vm) };
    let cls_name = a.class_name(cls);
    let tg = a
        .get_field_ptr(vm, "_transferableGroupType")
        .ok()
        .and_then(|s| a.read_string(s))
        .unwrap_or_default();
    let mut parts = vec![cls_name, tg];
    for (f, fname) in a.list_instance_fields(cls) {
        let lower = fname.to_ascii_lowercase();
        if lower.contains("path") || lower.contains("boneelementkey") {
            let mut fptr: *mut Il2CppObject = ptr::null_mut();
            unsafe { (a.field_get_value)(vm, f, &mut fptr as *mut _ as *mut c_void) };
            if fptr.is_null() {
                parts.push(String::new());
            } else if let Some(k) = read_path_key_str(a, fptr) {
                parts.push(k);
            } else {
                parts.push(String::new());
            }
        }
    }
    parts.join("|")
}

fn try_extract_en_label(a: &Il2CppApi, vm: *mut Il2CppObject) -> Option<String> {
    for field_name in ["_model", "_parameterModel", "model", "parameterModel"] {
        if let Ok(pm) = a.get_field_ptr(vm, field_name) {
            if !pm.is_null() {
                for key_field in ["translationKey", "_translationKey", "<TranslationKey>k__BackingField"] {
                    if let Ok(ks) = a.get_field_ptr(pm, key_field) {
                        if let Some(tkey) = a.read_string(ks) {
                            if let Some(en) = vrm_protocol::en_label_for_key(&tkey) {
                                return Some(en.to_string());
                            }
                        }
                    }
                }
                if a.has_method(pm, "get_TranslationKey", 0) {
                    if let Ok(Some(tkey)) = a.get_string(pm, "TranslationKey") {
                        if let Some(en) = vrm_protocol::en_label_for_key(&tkey) {
                            return Some(en.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

fn collect_clothing_instance_params(
    a: &Il2CppApi,
    inst: *mut Il2CppObject,
) -> Result<Vec<*mut Il2CppObject>> {
    // VRoid Studio >= 2.17.0: InstanceItemViewModel groups sliders into `Sections`
    // (`ParameterSectionViewModel`), each exposing `Parameters`.
    if a.has_method(inst, "get_Sections", 0) {
        let sections = a.enumerate(a.get_obj(inst, "Sections")?)?;
        let mut params = Vec::new();
        for sec in sections {
            if sec.is_null() {
                continue;
            }
            if a.has_method(sec, "get_Parameters", 0) {
                params.extend(a.enumerate(a.get_obj(sec, "Parameters")?)?);
            }
        }
        if !params.is_empty()
            || (!a.has_method(inst, "get_BlendShapeParameters", 0)
                && !a.has_method(inst, "get_Parameters", 0))
        {
            return Ok(params);
        }
    }

    // Legacy VRoid Studio (< 2.17.0): InstanceItemViewModel exposes flat `BlendShapeParameters`.
    if a.has_method(inst, "get_BlendShapeParameters", 0) {
        let params_col = a.get_obj(inst, "BlendShapeParameters")?;
        return a.enumerate(params_col);
    }

    // Fallback if a version exposes flat `Parameters` directly on the instance.
    if a.has_method(inst, "get_Parameters", 0) {
        let params_col = a.get_obj(inst, "Parameters")?;
        return a.enumerate(params_col);
    }

    bail!(
        "METHOD_NOT_FOUND: {} exposes neither get_Sections, get_BlendShapeParameters, nor get_Parameters",
        a.obj_full_name(inst)
    )
}

pub fn collect_slider_entries(
    a: &Il2CppApi,
    m: &LiveModel,
    domain: &str,
) -> Result<Vec<SliderEntry>> {
    let mut out = Vec::new();
    match domain {
        "clothing" | "outfit" => {
            let editor = a.get_obj(m.edit_root, "ClothingEditor")?;
            let instances = a.enumerate(a.get_obj(editor, "Instances")?)?;
            for inst in instances {
                if inst.is_null() {
                    continue;
                }
                let info = a.get_field_ptr(inst, "transferableGroupInfo")?;
                if info.is_null() {
                    continue;
                }
                let group_id = a.get_string(info, "Id")?.unwrap_or_default();
                let group_type = a.get_string(info, "Type")?.unwrap_or_default();
                let cat_short = group_type
                    .rsplit('.')
                    .next()
                    .unwrap_or(&group_type)
                    .to_string();
                let raw_params = collect_clothing_instance_params(a, inst)?;
                for (i, p) in raw_params.into_iter().enumerate() {
                    if p.is_null() {
                        continue;
                    }
                    let vm_type = a.obj_class_name(p);
                    if !ALLOWED_MORPH_VMS.contains(&vm_type.as_str()) {
                        continue;
                    }
                    let mut entry = build_slider_entry(
                        a,
                        p,
                        format!("clothing/{group_id}/{i:03}"),
                        cat_short.clone(),
                        group_type.clone(),
                    )?;
                    entry.canonical = format!("{group_id}|{}", entry.canonical);
                    out.push(entry);
                }
            }
        }
        "face" | "body" => {
            let selector = selector_for_area(a, m.edit_root, domain)?;
            let cats = walk_categories(a, selector)?;
            for cat in cats {
                let pc = if a.has_method(cat, "get_ParameterCategoryViewModel", 0) {
                    a.get_obj(cat, "ParameterCategoryViewModel")?
                } else if a.has_method(cat, "get_Parameters", 0) {
                    cat
                } else {
                    ptr::null_mut()
                };
                if pc.is_null() {
                    continue;
                }
                let tkey = a.get_string(cat, "TranslationKey")?.unwrap_or_default();
                let cat_short = tkey.rsplit('.').next().unwrap_or(&tkey).to_string();
                let cat_name = a.get_string(cat, "Name")?.unwrap_or_else(|| cat_short.clone());
                let params_col = a.get_obj(pc, "Parameters")?;
                for (i, p) in a.enumerate(params_col)?.into_iter().enumerate() {
                    if p.is_null() {
                        continue;
                    }
                    let vm_type = a.obj_class_name(p);
                    if !ALLOWED_MORPH_VMS.contains(&vm_type.as_str()) {
                        continue;
                    }
                    out.push(build_slider_entry(
                        a,
                        p,
                        format!("{domain}/{cat_short}/{i:03}"),
                        cat_name.clone(),
                        tkey.clone(),
                    )?);
                }
            }
        }
        _ => bail!("collect_slider_entries only supports face, body, or clothing"),
    }
    Ok(out)
}

fn build_slider_entry(
    a: &Il2CppApi,
    p: *mut Il2CppObject,
    id: String,
    category: String,
    category_key: String,
) -> Result<SliderEntry> {
    let vm_type = a.obj_class_name(p);
    let is_combined = a.has_method(p, "get_CombinedValue", 0);
    let (prop_getter, prop_setter) = if is_combined {
        ("get_CombinedValue", "set_CombinedValue")
    } else {
        ("get_ModelValue", "set_ModelValue")
    };
    let label = a.get_string(p, "Label")?.unwrap_or_default();
    let key = extract_param_key(a, p);
    let en_label = try_extract_en_label(a, p)
        .or_else(|| key.as_deref().and_then(vrm_protocol::en_label_for_param_key));
    let val = a.get_f32(p, prop_getter)?;
    let min = a.get_f32(p, "MinValue")?;
    let max = a.get_f32(p, "MaxValue")?;
    let editable = a.get_bool(p, "IsEditable").unwrap_or(true);
    let canonical = canonical_key_of(a, p);

    Ok(SliderEntry {
        vm: p,
        id,
        key,
        label,
        en_label,
        category,
        category_key,
        vm_type,
        canonical,
        prop_setter,
        prop_getter,
        value: (val * 10000.0).round() / 10000.0,
        min,
        max,
        editable,
    })
}

struct GeneralOrExprEntry {
    target: *mut Il2CppObject,
    prop: String,
    id: String,
    label: String,
    category: String,
    is_bool: bool,
    val_f32: f32,
    val_bool: bool,
    min: f32,
    max: f32,
}

fn collect_general_entries(a: &Il2CppApi, m: &LiveModel) -> Result<Vec<GeneralOrExprEntry>> {
    let g = a.get_obj(m.edit_root, "GeneralEditor")?;
    let specs: &[(&str, &[(&str, &[&str])])] = &[
        (
            "EyeExcursionEditor",
            &[(
                "",
                &[
                    "HorizontalInner",
                    "HorizontalOuter",
                    "VerticalUpper",
                    "VerticalLower",
                ],
            )],
        ),
        (
            "OutlineParameterEditor",
            &[
                ("HairParameterSet", &["OutlineWidth"]),
                ("FaceParameterSet", &["OutlineWidth"]),
                ("BodyParameterSet", &["OutlineWidth"]),
                ("AccessoryParameterSet", &["OutlineWidth"]),
            ],
        ),
        (
            "RimLightEditor",
            &[
                ("HairParameterSet", &["Strength", "Compression"]),
                ("FaceParameterSet", &["Strength", "Compression"]),
                ("BodyParameterSet", &["Strength", "Compression"]),
            ],
        ),
        (
            "ShadingParameterEditor",
            &[
                (
                    "FaceParameterSet",
                    &["NormalSmoothing", "ShadingShift", "ShadingToony"],
                ),
                ("HairParameterSet", &["ShadingShift", "ShadingToony"]),
                ("BodyParameterSet", &["ShadingShift", "ShadingToony"]),
            ],
        ),
        (
            "SpringBonePropertyEditor",
            &[
                ("", &["ErrorReduction"]),
                ("ClothingParameterSet", &["Amplitude"]),
                ("AccessoryParameterSet", &["Amplitude"]),
                ("BodyParameterSet", &["Amplitude"]),
            ],
        ),
    ];

    let mut out = Vec::new();
    for (editor_name, sets) in specs {
        let ed = a.get_obj(g, editor_name)?;
        if ed.is_null() {
            continue;
        }
        let cat_label = a.display_label(ed, editor_name);
        for (set_name, props) in *sets {
            let obj = if set_name.is_empty() {
                ed
            } else {
                a.get_obj(ed, set_name)?
            };
            if obj.is_null() {
                continue;
            }
            for &prop in *props {
                let id = if set_name.is_empty() {
                    format!("general/{editor_name}/{prop}")
                } else {
                    format!("general/{editor_name}/{set_name}/{prop}")
                };
                let is_bool = prop == "ErrorReduction";
                let (min, max) = if prop == "ShadingShift" {
                    (-1.0, 1.0)
                } else if matches!(prop, "ShadingToony" | "NormalSmoothing" | "OutlineWidth") {
                    (0.0, 1.0)
                } else {
                    (0.0, 100.0)
                };
                let val_bool = if is_bool {
                    a.get_bool(obj, prop)?
                } else {
                    false
                };
                let val_f32 = if !is_bool {
                    (a.get_f32(obj, prop)? * 10000.0).round() / 10000.0
                } else {
                    0.0
                };
                out.push(GeneralOrExprEntry {
                    target: obj,
                    prop: prop.to_string(),
                    id,
                    label: if set_name.is_empty() {
                        prop.to_string()
                    } else {
                        format!("{set_name}.{prop}")
                    },
                    category: cat_label.clone(),
                    is_bool,
                    val_f32,
                    val_bool,
                    min,
                    max,
                });
            }
        }
    }
    Ok(out)
}

fn collect_expression_entries(
    a: &Il2CppApi,
    m: &LiveModel,
    scope: Option<&str>,
) -> Result<Vec<GeneralOrExprEntry>> {
    let face = a.get_obj(m.edit_root, "FaceEditor")?;
    let cats = a.enumerate(a.get_obj(face, "ExpressionParameterCategories")?)?;
    let mut out = Vec::new();
    for c in cats {
        if c.is_null() {
            continue;
        }
        let compat = a
            .get_string(c, "SynthesizedCompatKey")?
            .unwrap_or_default();
        let expr_id = compat.rsplit('.').next().unwrap_or(&compat).to_string();
        if let Some(sc) = scope {
            if !sc.is_empty() && !expr_id.eq_ignore_ascii_case(sc) {
                continue;
            }
        }
        let expr_label = a.display_label(c, &expr_id);
        let parts = a.enumerate(a.get_obj(c, "ParameterParts")?)?;
        for (pi, part) in parts.into_iter().enumerate() {
            let part_label = a.display_label(part, "");
            let p_items = a.enumerate(a.get_obj(part, "Parameters")?)?;
            for (pj, p) in p_items.into_iter().enumerate() {
                let p_label = a.display_label(p, &format!("{pi}_{pj}"));
                let val = (a.get_f32(p, "Value")? * 10000.0).round() / 10000.0;
                let min = a.get_f32(p, "MinValue").unwrap_or(0.0);
                let max = a.get_f32(p, "MaxValue").unwrap_or(1.0);
                out.push(GeneralOrExprEntry {
                    target: p,
                    prop: "Value".into(),
                    id: format!("expressions/{expr_id}/{pi}/{pj}"),
                    label: if part_label.is_empty() {
                        p_label
                    } else {
                        format!("{part_label} / {p_label}")
                    },
                    category: format!("{expr_id} ({expr_label})"),
                    is_bool: false,
                    val_f32: val,
                    val_bool: false,
                    min,
                    max,
                });
            }
        }
    }
    Ok(out)
}

pub fn list_params(params: &Value) -> Result<Value> {
    let domain = params
        .get("domain")
        .or_else(|| params.get("area"))
        .and_then(|v| v.as_str())
        .unwrap_or("face")
        .to_ascii_lowercase();
    let category_filter = params
        .get("category")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let search_filter = params
        .get("search")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let scope = params
        .get("scope")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let unique_only = params
        .get("unique_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let non_zero_only = params
        .get("non_zero_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let expected = check_expected_token(params).map(|s| s.to_string());

    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        match domain.as_str() {
            "face" | "body" | "clothing" | "outfit" => {
                let entries = collect_slider_entries(a, &m, &domain)?;
                // Prefer specific sub-categories (EyeSet, Nose, etc.) as primary over aggregate FaceSet!
                let mut canonical_owner: HashMap<String, String> = HashMap::new();
                for e in entries.iter().filter(|e| !e.category_key.ends_with(".FaceSet")) {
                    canonical_owner
                        .entry(e.canonical.clone())
                        .or_insert_with(|| e.id.clone());
                }
                for e in &entries {
                    canonical_owner
                        .entry(e.canonical.clone())
                        .or_insert_with(|| e.id.clone());
                }

                let mut items = Vec::new();
                let mut categories = Vec::new();
                let mut seen_cats = HashSet::new();

                for e in &entries {
                    if seen_cats.insert(e.category.clone()) {
                        categories.push(json!({
                            "name": e.category,
                            "key": e.category_key.rsplit('.').next().unwrap_or(&e.category_key),
                        }));
                    }
                    let primary_id = canonical_owner.get(&e.canonical).cloned();
                    let alias_of = primary_id.filter(|pid| pid != &e.id);
                    if unique_only && alias_of.is_some() && category_filter.is_none() {
                        continue;
                    }
                    if non_zero_only && e.value.abs() < 1e-4 {
                        continue;
                    }
                    if let Some(ref cf) = category_filter {
                        let c_short = e
                            .category_key
                            .rsplit('.')
                            .next()
                            .unwrap_or(&e.category_key)
                            .to_ascii_lowercase();
                        if !e.category.to_ascii_lowercase().contains(cf) && &c_short != cf {
                            continue;
                        }
                    }
                    if let Some(ref sf) = search_filter {
                        let hay = format!(
                            "{} {} {} {} {}",
                            e.id,
                            e.key.as_deref().unwrap_or(""),
                            e.label,
                            e.en_label.as_deref().unwrap_or(""),
                            e.category
                        )
                        .to_ascii_lowercase();
                        if !hay.contains(sf) {
                            continue;
                        }
                    }
                    let mut obj = json!({
                        "id": e.id,
                        "label": e.label,
                        "category": e.category,
                        "value": e.value,
                        "min": e.min,
                        "max": e.max,
                        "editable": e.editable,
                    });
                    if let Some(ref k) = e.key {
                        obj["key"] = json!(k);
                    }
                    if let Some(ref en) = e.en_label {
                        if en != &e.label {
                            obj["en_label"] = json!(en);
                        }
                    }
                    if let Some(alias) = alias_of {
                        obj["alias_of"] = json!(alias);
                    }
                    items.push(obj);
                }

                Ok(json!({
                    "model_token": m.token,
                    "domain": domain,
                    "categories": categories,
                    "count": items.len(),
                    "parameters": items,
                }))
            }
            "general" | "look" => {
                let entries = collect_general_entries(a, &m)?;
                let mut items = Vec::new();
                for e in entries {
                    if let Some(ref sf) = search_filter {
                        let hay =
                            format!("{} {} {}", e.id, e.label, e.category).to_ascii_lowercase();
                        if !hay.contains(sf) {
                            continue;
                        }
                    }
                    items.push(json!({
                        "id": e.id,
                        "label": e.label,
                        "category": e.category,
                        "type": if e.is_bool { "bool" } else { "float" },
                        "value": if e.is_bool { json!(e.val_bool) } else { json!(e.val_f32) },
                        "min": e.min,
                        "max": e.max,
                        "editable": true,
                    }));
                }
                Ok(json!({
                    "model_token": m.token,
                    "domain": "general",
                    "count": items.len(),
                    "parameters": items,
                }))
            }
            "expressions" | "expression" => {
                let entries = collect_expression_entries(a, &m, scope.as_deref())?;
                let mut items = Vec::new();
                for e in entries {
                    if non_zero_only && e.val_f32.abs() < 1e-4 {
                        continue;
                    }
                    if let Some(ref sf) = search_filter {
                        let hay =
                            format!("{} {} {}", e.id, e.label, e.category).to_ascii_lowercase();
                        if !hay.contains(sf) {
                            continue;
                        }
                    }
                    items.push(json!({
                        "id": e.id,
                        "label": e.label,
                        "category": e.category,
                        "value": e.val_f32,
                        "min": e.min,
                        "max": e.max,
                        "editable": true,
                    }));
                }
                Ok(json!({
                    "model_token": m.token,
                    "domain": "expressions",
                    "count": items.len(),
                    "parameters": items,
                }))
            }
            other => bail!(
                "UNKNOWN_DOMAIN '{other}' (expected face, body, clothing, general, or expressions)"
            ),
        }
    })
}

fn match_slider<'a>(entries: &'a [SliderEntry], query: &str) -> Result<&'a SliderEntry> {
    if let Some(exact) = entries.iter().find(|e| e.id == query) {
        return Ok(exact);
    }
    let q_lower = query.to_ascii_lowercase();
    let mut matches: Vec<&SliderEntry> = entries
        .iter()
        .filter(|e| {
            let key_match = e
                .key
                .as_deref()
                .map(|k| {
                    k.eq_ignore_ascii_case(query)
                        || k.rsplit('.').next().unwrap_or(k).eq_ignore_ascii_case(query)
                })
                .unwrap_or(false);
            e.id.to_ascii_lowercase() == q_lower
                || key_match
                || e.label.to_ascii_lowercase() == q_lower
                || e.en_label
                    .as_deref()
                    .map(|en| en.to_ascii_lowercase() == q_lower)
                    .unwrap_or(false)
        })
        .collect();
    // Deduplicate aliases pointing to the exact same canonical parameter!
    let mut unique_canonicals = HashSet::new();
    matches.retain(|e| unique_canonicals.insert(e.canonical.clone()));

    if matches.len() == 1 {
        return Ok(matches[0]);
    }
    if matches.len() > 1 {
        let ids: Vec<String> = matches
            .iter()
            .map(|e| format!("{} ({} / {})", e.id, e.category, e.label))
            .collect();
        bail!(
            "AMBIGUOUS_PARAMETER '{query}' matches multiple distinct sliders: {}; use exact 'id'",
            ids.join(", ")
        );
    }
    bail!("UNKNOWN_PARAMETER: '{query}' (call list_params first to inspect valid ids/labels)")
}

pub fn set_params(params: &Value) -> Result<Value> {
    let domain = params
        .get("domain")
        .or_else(|| params.get("area"))
        .and_then(|v| v.as_str())
        .unwrap_or("face")
        .to_ascii_lowercase();
    let allow_overdrive = params
        .get("allow_overdrive")
        .or_else(|| params.get("allow_out_of_ui_range"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let expected = check_expected_token(params).map(|s| s.to_string());

    let changes_val = params
        .get("changes")
        .ok_or_else(|| anyhow!("Missing 'changes' array or object"))?;
    let mut raw_changes: Vec<(String, Value)> = Vec::new();
    if let Some(arr) = changes_val.as_array() {
        for item in arr {
            let id = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Each change item requires 'id' string"))?
                .to_string();
            let val = item
                .get("value")
                .cloned()
                .ok_or_else(|| anyhow!("Missing 'value' for parameter '{id}'"))?;
            raw_changes.push((id, val));
        }
    } else if let Some(map) = changes_val.as_object() {
        for (k, v) in map {
            raw_changes.push((k.clone(), v.clone()));
        }
    } else {
        bail!("'changes' must be an array of {{id, value}} or a {{id: value}} object");
    }

    if raw_changes.is_empty() || raw_changes.len() > 128 {
        bail!("BATCH_SIZE: expected 1..=128 changes, got {}", raw_changes.len());
    }

    let result = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;

        match domain.as_str() {
            "face" | "body" | "clothing" | "outfit" => {
                let entries = collect_slider_entries(a, &m, &domain)?;
                let mut seen_canonical = HashSet::new();
                let mut validated = Vec::with_capacity(raw_changes.len());

                for (q, val_json) in &raw_changes {
                    let entry = match_slider(&entries, q)?;
                    if !entry.editable {
                        bail!("PARAMETER_NOT_EDITABLE: '{}'", entry.id);
                    }
                    if !seen_canonical.insert(entry.canonical.clone()) {
                        bail!(
                            "DUPLICATE_PARAMETER_IN_BATCH: '{}' (or its alias)",
                            entry.id
                        );
                    }
                    let v = val_json
                        .as_f64()
                        .ok_or_else(|| anyhow!("INVALID_NUMBER for '{}'", entry.id))?
                        as f32;
                    if !v.is_finite() {
                        bail!("NON_FINITE_NUMBER for '{}' (NaN/Infinity forbidden)", entry.id);
                    }
                    let span = (entry.max - entry.min).max(1.0);
                    let (lo, hi) = if allow_overdrive {
                        (entry.min - 5.0 * span, entry.max + 5.0 * span)
                    } else {
                        (entry.min.min(entry.value), entry.max.max(entry.value))
                    };
                    if v < lo - 1e-5 || v > hi + 1e-5 {
                        bail!(
                            "OUT_OF_RANGE: '{}' value {} outside [{}, {}] (pass allow_overdrive=true for stylized overdrive)",
                            entry.id,
                            v,
                            entry.min,
                            entry.max
                        );
                    }
                    validated.push((entry, v));
                }

                let mut applied = Vec::with_capacity(validated.len());
                let mut clamped_count = 0usize;
                for (entry, v) in validated {
                    let before = entry.value;
                    if (before - v).abs() > 1e-6 {
                        a.set_f32(entry.vm, entry.prop_setter, v)?;
                    }
                    let after = (a.get_f32(entry.vm, entry.prop_getter)? * 10000.0).round() / 10000.0;
                    let clamped = (after - v).abs() > 1e-3;
                    if clamped {
                        clamped_count += 1;
                    }
                    applied.push(json!({
                        "id": entry.id,
                        "label": entry.label,
                        "before": before,
                        "requested": v,
                        "after": after,
                        "clamped": clamped,
                    }));
                }

                Ok(json!({
                    "ok": true,
                    "domain": domain,
                    "applied_count": applied.len(),
                    "clamped_count": clamped_count,
                    "applied": applied,
                    "model_token": m.token,
                }))
            }
            "general" | "look" | "expressions" | "expression" => {
                let scope = params.get("scope").and_then(|v| v.as_str());
                let entries = if domain.starts_with("general") || domain == "look" {
                    collect_general_entries(a, &m)?
                } else {
                    collect_expression_entries(a, &m, scope)?
                };
                let mut applied = Vec::new();
                let mut clamped_count = 0usize;
                for (q, val_json) in &raw_changes {
                    let e = entries
                        .iter()
                        .find(|e| e.id == *q || e.label.eq_ignore_ascii_case(q))
                        .ok_or_else(|| anyhow!("UNKNOWN_PARAMETER: '{q}'"))?;
                    if e.is_bool {
                        let b = val_json
                            .as_bool()
                            .ok_or_else(|| anyhow!("BOOLEAN_REQUIRED for '{}'", e.id))?;
                        a.set_bool(e.target, &e.prop, b)?;
                        let after = a.get_bool(e.target, &e.prop)?;
                        applied.push(json!({
                            "id": e.id,
                            "before": e.val_bool,
                            "requested": b,
                            "after": after,
                            "clamped": false,
                        }));
                    } else {
                        let v = val_json
                            .as_f64()
                            .ok_or_else(|| anyhow!("INVALID_NUMBER for '{}'", e.id))?
                            as f32;
                        if !v.is_finite() {
                            bail!("NON_FINITE_NUMBER for '{}'", e.id);
                        }
                        if !allow_overdrive && (v < e.min - 1e-5 || v > e.max + 1e-5) {
                            bail!("OUT_OF_RANGE: '{}' {} not in [{}, {}]", e.id, v, e.min, e.max);
                        }
                        a.set_f32(e.target, &e.prop, v)?;
                        let after = (a.get_f32(e.target, &e.prop)? * 10000.0).round() / 10000.0;
                        let clamped = (after - v).abs() > 1e-3;
                        if clamped {
                            clamped_count += 1;
                        }
                        applied.push(json!({
                            "id": e.id,
                            "before": e.val_f32,
                            "requested": v,
                            "after": after,
                            "clamped": clamped,
                        }));
                    }
                }
                Ok(json!({
                    "ok": true,
                    "domain": domain,
                    "applied_count": applied.len(),
                    "clamped_count": clamped_count,
                    "applied": applied,
                    "model_token": m.token,
                }))
            }
            other => bail!("UNSUPPORTED_DOMAIN: '{other}'"),
        }
    })?;

    wait_until_settled(2, Duration::from_secs(15))?;
    Ok(result)
}

pub fn reset_params(params: &Value) -> Result<Value> {
    let domain = params
        .get("domain")
        .or_else(|| params.get("area"))
        .and_then(|v| v.as_str())
        .unwrap_or("face")
        .to_ascii_lowercase();
    let category = params
        .get("category")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let ids: Option<Vec<String>> = params.get("ids").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect()
    });
    let expected = check_expected_token(params).map(|s| s.to_string());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let entries = collect_slider_entries(a, &m, &domain)?;
        let mut seen_canonical = HashSet::new();
        let mut reset_list = Vec::new();

        for e in &entries {
            if !e.editable {
                continue;
            }
            let matched = if let Some(ref id_list) = ids {
                id_list
                    .iter()
                    .any(|q| q == &e.id || e.label.eq_ignore_ascii_case(q))
            } else if let Some(ref cat) = category {
                let c_short = e
                    .category_key
                    .rsplit('.')
                    .next()
                    .unwrap_or(&e.category_key)
                    .to_ascii_lowercase();
                e.category.to_ascii_lowercase().contains(cat) || &c_short == cat
            } else {
                true
            };
            if !matched || !seen_canonical.insert(e.canonical.clone()) {
                continue;
            }
            let default_val = 0.0f32.clamp(e.min, e.max);
            if (e.value - default_val).abs() > 1e-5 {
                a.set_f32(e.vm, e.prop_setter, default_val)?;
                reset_list.push(json!({
                    "id": e.id,
                    "label": e.label,
                    "before": e.value,
                    "after": default_val,
                }));
            }
        }
        Ok(json!({
            "ok": true,
            "domain": domain,
            "reset_count": reset_list.len(),
            "reset": reset_list,
            "model_token": m.token,
        }))
    })?;

    wait_until_settled(2, Duration::from_secs(15))?;
    Ok(res)
}

pub fn get_height() -> Result<Value> {
    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, None)?;
        let bh = a.get_obj(a.get_obj(m.edit_root, "BodyEditor")?, "BodyHeight")?;
        let cached_cm = a.get_f32(bh, "BodyHeightValue")?;
        let live_cm = a.get_f32(bh, "GetBodyHeight")? * 100.0;
        let label = a.get_string(bh, "BodyHeightLabel")?.unwrap_or_default();
        Ok(json!({
            "model_token": m.token,
            "height_cm": (live_cm * 100.0).round() / 100.0,
            "ui_cached_cm": (cached_cm * 100.0).round() / 100.0,
            "label": label,
        }))
    })
}

pub fn set_height(params: &Value) -> Result<Value> {
    let target_cm = params
        .get("cm")
        .or_else(|| params.get("centimeters"))
        .and_then(|v| v.as_f64())
        .ok_or_else(|| anyhow!("Missing 'cm' target height in centimeters"))?
        as f32;
    if !target_cm.is_finite() || !(30.0..=350.0).contains(&target_cm) {
        bail!("HEIGHT_OUT_OF_RANGE: target cm must be within 30..=350");
    }
    let tolerance = params
        .get("tolerance_cm")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.08)
        .clamp(0.01, 2.0) as f32;
    let expected = check_expected_token(params).map(|s| s.to_string());

    // Find height slider and perform secant/binary refinement across frames
    let before_cm = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let bh = a.get_obj(a.get_obj(m.edit_root, "BodyEditor")?, "BodyHeight")?;
        Ok(a.get_f32(bh, "GetBodyHeight")? * 100.0)
    })?;

    // Binary search over Body Size / Height slider in [-2.5, 3.5]
    let mut lo = -2.0f32;
    let mut hi = 3.0f32;
    let mut last_cm = before_cm;

    for _ in 0..18 {
        if (last_cm - target_cm).abs() <= tolerance {
            break;
        }
        let mid = 0.5 * (lo + hi);
        crate::run_on_main_thread(|a| {
            let m = resolve_live_model(a, None)?;
            let entries = collect_slider_entries(a, &m, "body")?;
            let height_slider = entries
                .iter()
                .find(|e| {
                    let en = e.en_label.as_deref().unwrap_or("");
                    en.contains("Body Height")
                        || e.label.contains("Body Size")
                        || e.label.contains("全身")
                        || e.id.ends_with("/000")
                })
                .ok_or_else(|| anyhow!("Body height slider not found"))?;
            a.set_f32(height_slider.vm, height_slider.prop_setter, mid)?;
            Ok(())
        })?;
        wait_until_settled(1, Duration::from_secs(10))?;
        last_cm = crate::run_on_main_thread(|a| {
            let m = resolve_live_model(a, None)?;
            let bh = a.get_obj(a.get_obj(m.edit_root, "BodyEditor")?, "BodyHeight")?;
            Ok(a.get_f32(bh, "GetBodyHeight")? * 100.0)
        })?;
        if last_cm < target_cm {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    let after = get_height()?;
    Ok(json!({
        "ok": true,
        "target_cm": target_cm,
        "before_cm": (before_cm * 100.0).round() / 100.0,
        "after_cm": after.get("height_cm"),
        "model_token": after.get("model_token"),
    }))
}
