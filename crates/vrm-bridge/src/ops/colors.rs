use crate::il2cpp::{ColorRgba, GcHandle, Il2CppApi, Il2CppObject};
use crate::ops::state::{
    check_expected_token, ensure_edit_screen, resolve_live_model, selector_for_area,
    wait_until_settled, walk_categories, LiveModel,
};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::Duration;

static COLOR_VM_CACHE: Mutex<Option<(String, HashMap<String, GcHandle>)>> = Mutex::new(None);

pub struct ColorSlotEntry {
    pub target: *mut Il2CppObject,
    pub prop: &'static str,
    pub id: String,
    pub category: String,
    pub label: String,
    pub rgba: [f32; 4],
    pub available: bool,
}

fn get_or_create_color_vm(
    a: &Il2CppApi,
    m: &LiveModel,
    key: &str,
    color_model: *mut Il2CppObject,
) -> Result<*mut Il2CppObject> {
    let mut guard = COLOR_VM_CACHE
        .lock()
        .map_err(|_| anyhow!("COLOR_VM_CACHE poisoned"))?;
    if guard.as_ref().map(|(tok, _)| tok != &m.token).unwrap_or(true) {
        *guard = Some((m.token.clone(), HashMap::new()));
    }
    let (_, map) = guard.as_mut().unwrap();
    if let Some(h) = map.get(key) {
        let p = h.target();
        if !p.is_null() {
            return Ok(p);
        }
    }
    let vm_cls = a.find_class(
        "VRoid.Studio",
        "VRoid.Studio.ColorSelection.ViewModel.CategoryColorSelection",
    )?;
    let vm_obj = a.alloc_object(vm_cls)?;
    let resources = a.get_obj(m.edit_root, "Resources")?;
    let palette = a.get_obj(m.edit_root, "ColorPalette")?;
    a.invoke(
        vm_obj,
        ".ctor",
        &[
            resources as *mut c_void,
            m.engine as *mut c_void,
            color_model as *mut c_void,
            palette as *mut c_void,
        ],
    )?;
    map.insert(key.to_string(), GcHandle::new(vm_obj)?);
    Ok(vm_obj)
}

fn read_unity_color(a: &Il2CppApi, obj: *mut Il2CppObject, prop: &str) -> Result<[f32; 4]> {
    let getter = format!("get_{prop}");
    let boxed = a.invoke(obj, &getter, &[])?;
    let c = a.unbox::<ColorRgba>(boxed)?;
    let round4 = |v: f32| (v * 10000.0).round() / 10000.0;
    Ok([round4(c.r), round4(c.g), round4(c.b), round4(c.a)])
}

fn write_unity_color(
    a: &Il2CppApi,
    obj: *mut Il2CppObject,
    prop: &str,
    rgba: [f32; 4],
) -> Result<()> {
    let setter = format!("set_{prop}");
    let mut c = ColorRgba {
        r: rgba[0],
        g: rgba[1],
        b: rgba[2],
        a: rgba[3],
    };
    a.invoke(obj, &setter, &[&mut c as *mut ColorRgba as *mut c_void])?;
    Ok(())
}

pub fn collect_color_entries(a: &Il2CppApi, m: &LiveModel) -> Result<Vec<ColorSlotEntry>> {
    let mut out = Vec::new();
    let collection = a.get_field_ptr(m.main_model, "categoryColorSelectionCollection")?;
    let dict = a.get_field_ptr(collection, "_categoryColorSelections")?;
    let models = a.enumerate(a.get_obj(dict, "Values")?)?;

    for cm in models {
        if cm.is_null() {
            continue;
        }
        let tg_type = a.get_string(cm, "TransferableGroupType")?.unwrap_or_default();
        let group_short = tg_type.rsplit('.').next().unwrap_or(&tg_type).to_string();
        let vm = get_or_create_color_vm(a, m, &group_short, cm)?;
        let selections = a.enumerate(a.get_obj(vm, "ColorSelections")?)?;
        for sel in selections {
            if sel.is_null() {
                continue;
            }
            let sel_label = a.display_label(sel, &group_short);
            let subs = a.enumerate(a.get_obj(sel, "SubColorSelections")?)?;
            for sub in subs {
                if sub.is_null() {
                    continue;
                }
                let sm = a.get_field_ptr(sub, "_model")?;
                let tkey = a.get_string(sm, "TranslationKey")?.unwrap_or_default();
                let sub_short = tkey.rsplit('.').next().unwrap_or(&tkey).to_string();
                let avail_box =
                    a.invoke(sm, "GetIsAvailable", &[m.engine as *mut c_void])?;
                let available = a.unbox::<u8>(avail_box)? != 0;
                let rgba = read_unity_color(a, sub, "Color")?;
                let sub_label = a.display_label(sub, &sub_short);
                out.push(ColorSlotEntry {
                    target: sub,
                    prop: "Color",
                    id: format!("colors/{group_short}/{sub_short}"),
                    category: format!("{group_short} ({sel_label})"),
                    label: sub_label,
                    rgba,
                    available,
                });
            }
        }
    }

    // Also expose Hair global color (`HairEditor.HairSetColor`)
    if let Ok(hair_ed) = a.get_obj(m.edit_root, "HairEditor") {
        if !hair_ed.is_null() {
            if let Ok(hair_sel) = selector_for_area(a, m.edit_root, "hair") {
                if let Ok(cats) = walk_categories(a, hair_sel) {
                    if let Some(hset) = cats.into_iter().find(|&c| {
                        a.get_string(c, "TranslationKey")
                            .ok()
                            .flatten()
                            .map(|k| k.ends_with(".HairSet"))
                            .unwrap_or(false)
                    }) {
                        let _ = a.invoke(hair_sel, "set_SelectedCategory", &[hset as *mut c_void]);
                    }
                }
            }
            if let Ok(rgba) = read_unity_color(a, hair_ed, "HairSetColor") {
                out.push(ColorSlotEntry {
                    target: hair_ed,
                    prop: "HairSetColor",
                    id: "colors/Hair/All".into(),
                    category: "Hair (Global)".into(),
                    label: "All Hair Main Color".into(),
                    rgba,
                    available: true,
                });
            }
        }
    }

    // Also expose per-SharedHairMaterial colors (BaseColor + MaterialColor: Color, ShadeColor, OutlineColor, EmissionColor)
    if let Ok(active_model) = a.get_obj(m.context, "ActiveModel") {
        if let Ok(leaf_dict) = a.invoke(active_model, "GetActiveLeafTransferables", &[]) {
            if let Ok(leaf_keys) = a.get_obj(leaf_dict, "Keys") {
                if let Ok(mat_ids_col) = a.invoke(
                    active_model,
                    "GetSharedHairMaterialIdsReferredByTransferables",
                    &[leaf_keys as *mut c_void],
                ) {
                if let (Ok(shm_cls), Ok(q_hm_cls), Ok(q_mc_cls), Ok(q_bc_cls)) = (
                    a.find_class(
                        "VRoidCore",
                        "VRoidCore.Common.SpecificTypes.SharedHairMaterialPath",
                    ),
                    a.find_class(
                        "VRoidCore",
                        "VRoidCore.Editing.Query.AdvancedEdit.GetHairMaterialQuery",
                    ),
                    a.find_class(
                        "VRoidCore",
                        "VRoidCore.Editing.Query.GetMaterialColorQuery",
                    ),
                    a.find_class("VRoidCore", "VRoidCore.Editing.Query.GetBaseColorQuery"),
                ) {
                    let round4 = |v: f32| (v * 10000.0).round() / 10000.0;
                    for mat_id_obj in a.enumerate(mat_ids_col).unwrap_or_default() {
                        let Some(mat_id) = a.read_string(mat_id_obj) else {
                            continue;
                        };
                        let Ok(mat_path) = a.alloc_object(shm_cls) else {
                            continue;
                        };
                        let s_mid = a.new_string(&mat_id);
                        if a.invoke(mat_path, ".ctor", &[s_mid as *mut c_void]).is_err() {
                            continue;
                        }
                        let Ok(q_hm) = a.alloc_object(q_hm_cls) else {
                            continue;
                        };
                        if a.invoke(q_hm, ".ctor", &[mat_path as *mut c_void]).is_err() {
                            continue;
                        }
                        let Ok(hm_res) =
                            a.invoke(q_hm, "Execute", &[active_model as *mut c_void])
                        else {
                            continue;
                        };

                        fn walk_color_sec(
                            a: &Il2CppApi,
                            sec: *mut Il2CppObject,
                            mat_id: &str,
                            mat_path: *mut Il2CppObject,
                            active_model: *mut Il2CppObject,
                            q_mc_cls: *mut crate::il2cpp::Il2CppClass,
                            q_bc_cls: *mut crate::il2cpp::Il2CppClass,
                            round4: &dyn Fn(f32) -> f32,
                            out: &mut Vec<ColorSlotEntry>,
                        ) {
                            if sec.is_null() {
                                return;
                            }
                            let cname = a.obj_class_name(sec);
                            match cname.as_str() {
                                "MaterialColor" => {
                                    let pkey = a
                                        .get_field_ptr(sec, "parameterKey")
                                        .ok()
                                        .and_then(|s| a.read_string(s))
                                        .unwrap_or_default();
                                    if pkey.is_empty() {
                                        return;
                                    }
                                    if let Ok(q_mc) = a.alloc_object(q_mc_cls) {
                                        let s_pk = a.new_string(&pkey);
                                        if a.invoke(
                                            q_mc,
                                            ".ctor",
                                            &[mat_path as *mut c_void, s_pk as *mut c_void],
                                        )
                                        .is_ok()
                                        {
                                            if let Ok(c_box) = a.invoke(
                                                q_mc,
                                                "Execute",
                                                &[active_model as *mut c_void],
                                            ) {
                                                if let Ok(c) = a.unbox::<ColorRgba>(c_box) {
                                                    let short_id = &mat_id[..mat_id.len().min(8)];
                                                    out.push(ColorSlotEntry {
                                                        target: sec,
                                                        prop: "",
                                                        id: format!(
                                                            "colors/HairMaterial/{mat_id}/{pkey}"
                                                        ),
                                                        category: format!(
                                                            "HairMaterial ({short_id})"
                                                        ),
                                                        label: format!("Material {pkey}"),
                                                        rgba: [
                                                            round4(c.r),
                                                            round4(c.g),
                                                            round4(c.b),
                                                            round4(c.a),
                                                        ],
                                                        available: true,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                }
                                "BaseColor" => {
                                    let cid = a
                                        .get_field_ptr(sec, "colorId")
                                        .ok()
                                        .and_then(|s| a.read_string(s))
                                        .unwrap_or_default();
                                    let tkey = a
                                        .get_field_ptr(sec, "translationKey")
                                        .ok()
                                        .and_then(|s| a.read_string(s))
                                        .unwrap_or_default();
                                    if cid.is_empty() {
                                        return;
                                    }
                                    if let Ok(q_bc) = a.alloc_object(q_bc_cls) {
                                        let s_cid = a.new_string(&cid);
                                        if a.invoke(q_bc, ".ctor", &[s_cid as *mut c_void]).is_ok()
                                        {
                                            if let Ok(c_box) = a.invoke(
                                                q_bc,
                                                "Execute",
                                                &[active_model as *mut c_void],
                                            ) {
                                                if let Ok(c) = a.unbox::<ColorRgba>(c_box) {
                                                    let short_id = &mat_id[..mat_id.len().min(8)];
                                                    let tshort =
                                                        tkey.rsplit('.').next().unwrap_or("Overlay");
                                                    out.push(ColorSlotEntry {
                                                        target: sec,
                                                        prop: "",
                                                        id: format!(
                                                            "colors/HairBase/{cid}/{tshort}"
                                                        ),
                                                        category: format!(
                                                            "HairMaterial ({short_id})"
                                                        ),
                                                        label: format!("Hair {tshort}"),
                                                        rgba: [
                                                            round4(c.r),
                                                            round4(c.g),
                                                            round4(c.b),
                                                            round4(c.a),
                                                        ],
                                                        available: true,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                }
                                _ => {
                                    if let Ok(children) = a.get_field_ptr(sec, "childSections") {
                                        for ch in a.enumerate(children).unwrap_or_default() {
                                            walk_color_sec(
                                                a,
                                                ch,
                                                mat_id,
                                                mat_path,
                                                active_model,
                                                q_mc_cls,
                                                q_bc_cls,
                                                round4,
                                                out,
                                            );
                                        }
                                    }
                                    if let Ok(colors) = a.get_field_ptr(sec, "colors") {
                                        for ch in a.enumerate(colors).unwrap_or_default() {
                                            walk_color_sec(
                                                a,
                                                ch,
                                                mat_id,
                                                mat_path,
                                                active_model,
                                                q_mc_cls,
                                                q_bc_cls,
                                                round4,
                                                out,
                                            );
                                        }
                                    }
                                }
                            }
                        }

                        if let Ok(secs) = a.get_field_ptr(hm_res, "sections") {
                            for s in a.enumerate(secs).unwrap_or_default() {
                                walk_color_sec(
                                    a,
                                    s,
                                    &mat_id,
                                    mat_path,
                                    active_model,
                                    q_mc_cls,
                                    q_bc_cls,
                                    &round4,
                                    &mut out,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    }

    Ok(out)
}

pub fn list_colors(params: &Value) -> Result<Value> {
    let available_only = params
        .get("available_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let search_filter = params
        .get("search")
        .or_else(|| params.get("category"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let expected = check_expected_token(params).map(|s| s.to_string());

    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        let entries = collect_color_entries(a, &m)?;
        let mut items = Vec::new();
        for e in entries {
            if available_only && !e.available {
                continue;
            }
            if let Some(ref sf) = search_filter {
                let hay = format!("{} {} {}", e.id, e.category, e.label).to_ascii_lowercase();
                if !hay.contains(sf) {
                    continue;
                }
            }
            items.push(json!({
                "id": e.id,
                "category": e.category,
                "label": e.label,
                "hex": vrm_protocol::rgba_to_hex(e.rgba),
                "rgba": e.rgba,
                "available": e.available,
            }));
        }
        Ok(json!({
            "model_token": m.token,
            "count": items.len(),
            "colors": items,
        }))
    })
}

pub fn set_colors(params: &Value) -> Result<Value> {
    let expected = check_expected_token(params).map(|s| s.to_string());
    let ignore_unavailable = params
        .get("ignore_unavailable")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut raw_changes: Vec<(String, Value)> = Vec::new();
    if let Some(changes_val) = params.get("changes") {
        if let Some(arr) = changes_val.as_array() {
            for item in arr {
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Each color change needs 'id'"))?
                    .to_string();
                let color_v = item
                    .get("color")
                    .or_else(|| item.get("value"))
                    .cloned()
                    .ok_or_else(|| anyhow!("Missing 'color' for '{id}'"))?;
                raw_changes.push((id, color_v));
            }
        } else if let Some(map) = changes_val.as_object() {
            for (k, v) in map {
                raw_changes.push((k.clone(), v.clone()));
            }
        }
    } else if let (Some(id), Some(c)) = (
        params.get("id").and_then(|v| v.as_str()),
        params.get("color").or_else(|| params.get("value")),
    ) {
        raw_changes.push((id.to_string(), c.clone()));
    }

    if raw_changes.is_empty() {
        bail!("Provide 'changes' (array of {{id, color}} or object) or ('id', 'color')");
    }

    let parsed: Vec<(String, [f32; 4])> = raw_changes
        .into_iter()
        .map(|(id, cv)| {
            let rgba = vrm_protocol::parse_rgba_color(&cv).map_err(|e| anyhow!("{id}: {e}"))?;
            Ok((id, rgba))
        })
        .collect::<Result<_>>()?;

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let entries = collect_color_entries(a, &m)?;
        let mut applied = Vec::new();
        let mut skipped_unavailable = Vec::new();

        for (id_q, rgba) in &parsed {
            if let Some(rest) = id_q.strip_prefix("colors/HairBase/") {
                let color_id = rest.split('/').next().unwrap_or(rest);
                let cmd_cls = a.find_class(
                    "VRoidCore",
                    "VRoidCore.Editing.History.Command.SetBaseColorCommand",
                )?;
                let cmd = a.alloc_object(cmd_cls)?;
                let s_cid = a.new_string(color_id);
                let mut c = ColorRgba {
                    r: rgba[0],
                    g: rgba[1],
                    b: rgba[2],
                    a: rgba[3],
                };
                a.invoke(
                    cmd,
                    ".ctor",
                    &[
                        s_cid as *mut c_void,
                        &mut c as *mut ColorRgba as *mut c_void,
                    ],
                )?;
                a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])?;
                // Also ensure disableFlagBoolId is false if found in entries
                if let Some(ent) = entries.iter().find(|e| e.id.eq_ignore_ascii_case(id_q)) {
                    if !ent.target.is_null() {
                        if let Ok(df_ptr) = a.get_field_ptr(ent.target, "disableFlagBoolId") {
                            if let Some(df_id) = a.read_string(df_ptr).filter(|s| !s.is_empty()) {
                                if let Ok(bcmd_cls) = a.find_class(
                                    "VRoidCore",
                                    "VRoidCore.Editing.History.Command.SetBaseBoolCommand",
                                ) {
                                    if let Ok(bcmd) = a.alloc_object(bcmd_cls) {
                                        let s_df = a.new_string(&df_id);
                                        let mut val_false: u8 = 0;
                                        if a.invoke(
                                            bcmd,
                                            ".ctor",
                                            &[
                                                s_df as *mut c_void,
                                                &mut val_false as *mut u8 as *mut c_void,
                                            ],
                                        )
                                        .is_ok()
                                        {
                                            let _ = a.invoke(
                                                m.context,
                                                "ExecuteSyncCommand",
                                                &[bcmd as *mut c_void],
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                applied.push(json!({
                    "id": id_q,
                    "after_hex": vrm_protocol::rgba_to_hex(*rgba),
                    "after_rgba": rgba,
                }));
                continue;
            }
            if let Some(rest) = id_q.strip_prefix("colors/HairMaterial/") {
                if let Some((mat_id, param_key)) = rest.split_once('/') {
                    let shm_cls = a.find_class(
                        "VRoidCore",
                        "VRoidCore.Common.SpecificTypes.SharedHairMaterialPath",
                    )?;
                    let mat_path = a.alloc_object(shm_cls)?;
                    let s_mid = a.new_string(mat_id);
                    a.invoke(mat_path, ".ctor", &[s_mid as *mut c_void])?;
                    let cmd_cls = a.find_class(
                        "VRoidCore",
                        "VRoidCore.Editing.History.Command.SetMaterialColorCommand",
                    )?;
                    let cmd = a.alloc_object(cmd_cls)?;
                    let s_pkey = a.new_string(param_key);
                    let mut c = ColorRgba {
                        r: rgba[0],
                        g: rgba[1],
                        b: rgba[2],
                        a: rgba[3],
                    };
                    a.invoke(
                        cmd,
                        ".ctor",
                        &[
                            mat_path as *mut c_void,
                            s_pkey as *mut c_void,
                            &mut c as *mut ColorRgba as *mut c_void,
                        ],
                    )?;
                    a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])?;
                    // Clear disableValueId if present so custom MaterialColor is active
                    if let Some(ent) = entries.iter().find(|e| e.id.eq_ignore_ascii_case(id_q)) {
                        if !ent.target.is_null() {
                            if let Ok(dv_ptr) = a.get_field_ptr(ent.target, "disableValueId") {
                                if let Some(dv_id) = a.read_string(dv_ptr).filter(|s| !s.is_empty())
                                {
                                    if let Ok(bcmd_cls) = a.find_class(
                                        "VRoidCore",
                                        "VRoidCore.Editing.History.Command.SetBaseBoolCommand",
                                    ) {
                                        if let Ok(bcmd) = a.alloc_object(bcmd_cls) {
                                            let s_dv = a.new_string(&dv_id);
                                            let mut val_false: u8 = 0;
                                            if a.invoke(
                                                bcmd,
                                                ".ctor",
                                                &[
                                                    s_dv as *mut c_void,
                                                    &mut val_false as *mut u8 as *mut c_void,
                                                ],
                                            )
                                            .is_ok()
                                            {
                                                let _ = a.invoke(
                                                    m.context,
                                                    "ExecuteSyncCommand",
                                                    &[bcmd as *mut c_void],
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    applied.push(json!({
                        "id": id_q,
                        "after_hex": vrm_protocol::rgba_to_hex(*rgba),
                        "after_rgba": rgba,
                    }));
                    continue;
                }
            }
            let entry = entries
                .iter()
                .find(|e| e.id.eq_ignore_ascii_case(id_q))
                .ok_or_else(|| anyhow!("UNKNOWN_COLOR_ID: '{id_q}' (call list_colors first)"))?;
            if !entry.available {
                if ignore_unavailable {
                    skipped_unavailable.push(json!({
                        "id": entry.id,
                        "reason": "inactive_on_current_preset",
                    }));
                    continue;
                }
                bail!(
                    "COLOR_NOT_AVAILABLE: '{}' is inactive on the current preset (re-check list_colors after preset changes, or pass ignore_unavailable=true to skip inactive slots)",
                    entry.id
                );
            }
            let before_hex = vrm_protocol::rgba_to_hex(entry.rgba);
            write_unity_color(a, entry.target, entry.prop, *rgba)?;
            let after_rgba = read_unity_color(a, entry.target, entry.prop)?;
            applied.push(json!({
                "id": entry.id,
                "before_hex": before_hex,
                "after_hex": vrm_protocol::rgba_to_hex(after_rgba),
                "after_rgba": after_rgba,
            }));
        }

        Ok(json!({
            "ok": true,
            "applied_count": applied.len(),
            "applied": applied,
            "skipped_count": skipped_unavailable.len(),
            "skipped_unavailable": skipped_unavailable,
            "model_token": m.token,
        }))
    })?;

    wait_until_settled(3, Duration::from_secs(20))?;
    Ok(res)
}

